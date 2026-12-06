use anyhow::{Context, Result, anyhow, bail};
use bitcoin_hashes::sha256::Hash as Sha256Hash;
use clap::{CommandFactory, Parser, Subcommand};
use clap_mangen::Man;
use futures_util::StreamExt;
use goblin::Object;

mod nip82;
mod nsite;
mod pathcheck;
mod templates;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use nostr_blossom::prelude::BlossomClient;
use nostr_sdk::prelude::*;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env::consts::{ARCH, OS},
    fs,
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::PermissionsExt,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RELEASE_KIND: u16 = 9900;
const REVOCATION_KIND: u16 = 9901;
const PROTOCOL_VERSION: &str = "1";
const NETWORK_TIMEOUT_SECS: u64 = 15;
/// A package post-install script that hangs must not wedge an install forever.
const POST_INSTALL_SCRIPT_TIMEOUT_SECS: u64 = 300;
/// Keep a manifest from multiplying arbitrary work at install time.
const POST_INSTALL_SCRIPT_LIMIT: usize = 8;

/// A file a post-install action may replace or create: the previous contents
/// when it existed, or `None` when the action created it (so rollback removes
/// it). Used for systemd units and for the caches `compile-schemas` and
/// `update-mime-database` write.
type FileBackup = (PathBuf, Option<(Vec<u8>, fs::Permissions)>);

/// A stderr status line that animates when stderr is a terminal and falls
/// back to today's plain `eprint!`/`eprintln!` pair otherwise, so piped
/// output (CI logs, `npack daemon` supervisors) is byte-for-byte unchanged.
struct Spinner {
    bar: Option<ProgressBar>,
    message: String,
}

impl Spinner {
    fn start(message: impl Into<String>) -> Self {
        let message = message.into();
        if std::io::stderr().is_terminal() {
            let bar = ProgressBar::new_spinner();
            bar.set_draw_target(ProgressDrawTarget::stderr());
            bar.set_style(
                ProgressStyle::with_template("{spinner:.cyan} {msg}")
                    .expect("static spinner template is valid"),
            );
            bar.set_message(message.clone());
            bar.enable_steady_tick(Duration::from_millis(80));
            Spinner {
                bar: Some(bar),
                message,
            }
        } else {
            eprint!("{message}");
            let _ = io::stderr().flush();
            Spinner { bar: None, message }
        }
    }

    /// Completes the status line, appending `suffix` (e.g. " done in 0.4s").
    fn finish(self, suffix: &str) {
        match &self.bar {
            Some(bar) => bar.finish_with_message(format!("{}{suffix}", self.message)),
            None => eprintln!("{suffix}"),
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        if let Some(bar) = &self.bar
            && !bar.is_finished()
        {
            bar.finish_and_clear();
        }
    }
}

/// Whether human-readable stdout should be decorated with ANSI color,
/// honoring the `NO_COLOR` convention (https://no-color.org) and disabling
/// automatically when stdout isn't a terminal (piped output, `> file`).
fn color_enabled() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn paint(code: &str, text: &str) -> String {
    if color_enabled() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

fn green(text: &str) -> String {
    paint("32", text)
}

fn yellow(text: &str) -> String {
    paint("33", text)
}

fn red(text: &str) -> String {
    paint("31", text)
}

#[derive(Subcommand)]
enum TrustAction {
    /// Trust a publisher (npub, hex key, or name@domain).
    Add {
        #[arg(help = "npub, 64-character hex key, or NIP-05 name such as alice@example.com")]
        publisher: String,
        #[arg(
            short = 'y',
            long,
            help = "Trust without asking; required when stdin is not a terminal"
        )]
        yes: bool,
        #[arg(long, help = "Relay to look up the publisher's profile on")]
        relay: Vec<String>,
    },
    /// Stop trusting a publisher.
    Remove {
        #[arg(help = "npub, 64-character hex key, or NIP-05 name")]
        publisher: String,
    },
    /// List trusted publishers.
    List {
        #[arg(
            long,
            help = "Look up verified names (contacts relays and each publisher's domain)"
        )]
        names: bool,
        #[arg(long, help = "Relay to look up profiles on")]
        relay: Vec<String>,
    },
}

#[derive(Parser)]
#[command(name = "npack", version, about = "A Nostr-native package manager")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Built-in fallbacks used when `[network].relays` / `[storage].blossom` are
/// empty, so a first run works without hand-editing `config.toml`. These are
/// public community infrastructure npack does not operate; a user's own
/// config always wins, and `npack` never writes them to disk unless the user
/// saves settings (`SaveConfig`).
const DEFAULT_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
];
const DEFAULT_BLOSSOM_SERVERS: &[&str] =
    &["https://blossom.primal.net", "https://cdn.satellite.earth"];

#[derive(Debug, Clone, Default, Deserialize)]
struct Config {
    /// True when no `config.toml` existed at load time (the daemon reports it
    /// so a GUI can show a first-run screen). Not part of the file.
    #[serde(skip)]
    first_run: bool,
    /// True when the built-in default relays / Blossom servers are in use
    /// because the user's config named none.
    #[serde(skip)]
    relays_defaulted: bool,
    #[serde(skip)]
    blossom_defaulted: bool,
    #[serde(default)]
    network: NetworkConfig,
    #[serde(default)]
    storage: StorageConfig,
    #[serde(default)]
    trust: TrustConfig,
    #[serde(default)]
    install: InstallConfig,
    #[serde(default)]
    identity: IdentityConfig,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct NetworkConfig {
    #[serde(default)]
    relays: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StorageConfig {
    #[serde(default)]
    blossom: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TrustConfig {
    #[serde(default)]
    publishers: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct InstallConfig {
    #[serde(default)]
    user: bool,
    /// The platform this machine is (for example `omamobile`). Releases that
    /// name a different platform are skipped during resolve/update; releases
    /// with no `platform` tags stay eligible.
    #[serde(default)]
    platform: Option<String>,
    /// Opt-in: let packages from publishers in `[trust].publishers` run their
    /// `run-script` post-install action without asking for the
    /// `post-install-script` capability on every install/update.
    #[serde(default)]
    allow_post_install_from_trusted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct IdentityConfig {
    #[serde(default)]
    pubkey: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Lockfile {
    version: u32,
    packages: Vec<LockedPackage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct LockedPackage {
    publisher: String,
    name: String,
    version: String,
    sha256: String,
    dependencies: Vec<Dependency>,
    #[serde(default)]
    conflicts: Vec<Dependency>,
    #[serde(default)]
    runtime_requires: Vec<String>,
    #[serde(default)]
    provides: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Calculate the SHA-256 hash of a file.
    Hash {
        #[arg(help = "File to hash")]
        artifact: PathBuf,
    },
    /// Verify a package archive or external manifest.
    Verify {
        #[arg(help = "Package archive (.npk) or manifest file to verify")]
        target: PathBuf,
    },
    /// Install a local .npk or resolve and install a package from Nostr.
    Install {
        #[arg(help = "Path to a local .npk file, or [<publisher>/]<name> to resolve from Nostr")]
        target: String,
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "system",
            help = "Install into the current user's ~/.local prefix"
        )]
        user: bool,
        #[arg(
            long,
            conflicts_with = "user",
            help = "Install into the system prefix (the default)"
        )]
        system: bool,
        #[arg(
            long = "allow-capability",
            help = "Runtime capability this install may grant (e.g. service-manager, post-install-script); repeatable"
        )]
        allowed_capabilities: Vec<String>,
        #[arg(long = "relay", help = "Relay URL to query; repeatable")]
        relays: Vec<String>,
        #[arg(
            long = "server",
            help = "Blossom server URL to fetch the artifact from; repeatable"
        )]
        servers: Vec<String>,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(long, help = "Write the resolved dependency graph to a lockfile")]
        lockfile: Option<PathBuf>,
        #[arg(
            long,
            requires = "lockfile",
            help = "Only install packages pinned in --lockfile, failing if the resolved graph differs"
        )]
        locked: bool,
        #[arg(
            long,
            requires = "locked",
            help = "Use only the lockfile's pinned metadata; never contact relays or Blossom"
        )]
        offline: bool,
    },
    /// List installed packages.
    List {
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "system",
            help = "List packages installed in the user's prefix"
        )]
        user: bool,
        #[arg(
            long,
            conflicts_with = "user",
            help = "List packages installed in the system prefix"
        )]
        system: bool,
        #[arg(long, help = "Only packages declaring this provided capability")]
        provides: Option<String>,
        #[arg(long, help = "Emit machine-readable JSON results")]
        json: bool,
    },
    /// Check that npack is set up and working, and say how to fix what isn't.
    ///
    /// Reads the configuration, the package store, the catalogue and the local
    /// service, and (unless --offline) tests that the relays and download
    /// servers answer. It changes nothing. Exits with status 1 if it finds a
    /// problem that stops npack working.
    Doctor {
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(long, conflicts_with = "system", help = "Check the user's prefix")]
        user: bool,
        #[arg(long, conflicts_with = "user", help = "Check the system prefix")]
        system: bool,
        #[arg(long, help = "Skip the relay and download-server reachability checks")]
        offline: bool,
        #[arg(long, help = "Print the findings as JSON instead of a report")]
        json: bool,
    },
    /// Verify the files and metadata of installed packages.
    VerifyInstalled {
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "system",
            help = "Verify packages installed in the user's prefix"
        )]
        user: bool,
        #[arg(
            long,
            conflicts_with = "user",
            help = "Verify packages installed in the system prefix"
        )]
        system: bool,
    },
    /// Create a signed Nostr package release event.
    ReleaseEvent {
        #[arg(help = "Path to the package manifest")]
        manifest: PathBuf,
        #[arg(
            long,
            help = "32-byte hex-encoded Nostr secret key; defaults to the registered key"
        )]
        secret_key: Option<String>,
        #[arg(
            long,
            default_value_t = 0,
            help = "Event timestamp in unix seconds; 0 uses the current time"
        )]
        created_at: u64,
    },
    /// Verify a signed release event against a package manifest.
    VerifyEvent {
        #[arg(help = "Path to the signed release event JSON")]
        event: PathBuf,
        #[arg(help = "Path to the package manifest to check it against")]
        manifest: PathBuf,
    },
    /// Create a signed revocation event for a package release.
    RevokeEvent {
        #[arg(help = "Path to the release event being revoked")]
        event: PathBuf,
        #[arg(
            long,
            help = "32-byte hex-encoded Nostr secret key; defaults to the registered key"
        )]
        secret_key: Option<String>,
        #[arg(long, help = "Human-readable reason for the revocation")]
        reason: String,
        #[arg(
            long,
            default_value_t = 0,
            help = "Event timestamp in unix seconds; 0 uses the current time"
        )]
        created_at: u64,
    },
    /// Search the local package catalogue for available packages. Reads
    /// the catalogue built by `npack refresh` by default; pass --refresh or
    /// --no-cache to query relays directly instead.
    Search {
        #[arg(help = "Text to match against package names and publishers")]
        query: String,
        #[arg(
            long = "relay",
            help = "Relay URL to query with --refresh/--no-cache; repeatable"
        )]
        relays: Vec<String>,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(
            long,
            help = "Rebuild the local catalogue from relays now, then search it"
        )]
        refresh: bool,
        #[arg(
            long,
            help = "Only show this artifact kind (e.g. nix-recipe, or package for ordinary packages)"
        )]
        kind: Option<String>,
        #[arg(long, help = "Only releases that name this platform (e.g. omamobile)")]
        platform: Option<String>,
        #[arg(
            long,
            help = "Query relays directly for this search only, without touching the local catalogue"
        )]
        no_cache: bool,
        #[arg(
            long,
            help = "Local catalogue directory; defaults to the npack state dir"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            help = "Only packages listing this category (case-insensitive); see `npack categories`"
        )]
        category: Option<String>,
        #[arg(
            long,
            conflicts_with = "category",
            help = "Only packages that list no category"
        )]
        uncategorised: bool,
        #[arg(long, help = "Order results by: name or recent (newest first)")]
        sort: Option<String>,
        #[arg(long, help = "Show at most this many results")]
        limit: Option<usize>,
        #[arg(long, help = "Only packages declaring this provided capability")]
        provides: Option<String>,
        #[arg(long, help = "Emit machine-readable JSON results")]
        json: bool,
    },
    /// List the software categories in the local catalogue, with how many
    /// packages are in each.
    Categories {
        #[arg(long = "relay", help = "Relay URL to query with --refresh; repeatable")]
        relays: Vec<String>,
        #[arg(long, help = "Rebuild the local catalogue from relays now, then list")]
        refresh: bool,
        #[arg(
            long,
            help = "Include packages built for other operating systems or architectures"
        )]
        all_platforms: bool,
        #[arg(
            long,
            help = "Local catalogue directory; defaults to the npack state dir"
        )]
        store: Option<PathBuf>,
    },
    /// Rebuild the local package catalogue from Nostr relays, so `search`
    /// and `info` can browse it without a relay round trip on every call.
    Refresh {
        #[arg(long = "relay", help = "Relay URL to query; repeatable")]
        relays: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(
            long,
            help = "Local catalogue directory; defaults to the npack state dir"
        )]
        store: Option<PathBuf>,
    },
    /// Show a package's details from the local catalogue (run `npack
    /// refresh` first): latest version(s), dependencies, and trust/
    /// revocation state, without querying relays.
    Info {
        #[arg(help = "[<publisher>/]<name>")]
        reference: String,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(
            long,
            help = "Local catalogue directory; defaults to the npack state dir"
        )]
        store: Option<PathBuf>,
    },
    /// Download an artifact by its SHA-256 hash.
    Fetch {
        #[arg(help = "SHA-256 hash of the artifact to download")]
        sha256: String,
        #[arg(long, help = "Blossom server URL to fetch from")]
        server: Option<String>,
        #[arg(long, help = "Path to write the downloaded artifact to")]
        output: PathBuf,
    },
    /// Upload an artifact and publish its package events.
    Publish {
        #[arg(help = "Path to the package manifest")]
        manifest: PathBuf,
        #[arg(
            long,
            help = "32-byte hex-encoded Nostr secret key; defaults to the registered key"
        )]
        secret_key: Option<String>,
        #[arg(long = "relay", help = "Relay URL to publish to; repeatable")]
        relays: Vec<String>,
        #[arg(
            long = "server",
            help = "Blossom server URL to upload the artifact to; repeatable"
        )]
        servers: Vec<String>,
        #[arg(
            long = "artifact-url",
            help = "Use this already-hosted URL for the artifact (e.g. a GitHub raw file or release asset) instead of, or in addition to, uploading it to a Blossom server; repeatable"
        )]
        artifact_urls: Vec<String>,
        #[arg(
            long = "icon-url",
            help = "Use this already-hosted URL for the store icon instead of uploading it to a Blossom server; its SHA-256 is taken from the icon inside the package. Must be a direct https URL (no redirect), e.g. a raw.githubusercontent.com file at the release tag"
        )]
        icon_url: Option<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 write relays should be used")]
        pubkey: Option<String>,
    },
    /// Publish a signed Nostr text note
    Announce {
        #[arg(help = "Note text; omit to publish only --release-event")]
        content: Option<String>,
        #[arg(
            long,
            help = "Nostr secret key in nsec or 32-byte hexadecimal form; defaults to the registered key"
        )]
        secret_key: Option<String>,
        #[arg(long = "relay", help = "Relay URL to publish to; repeatable")]
        relays: Vec<String>,
        #[arg(
            long,
            help = "Attach a signed kind:9900 package release event JSON file"
        )]
        release_event: Option<PathBuf>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 write relays should be used")]
        pubkey: Option<String>,
    },
    /// Generate a new publisher key and register it in the OS credential store
    GenerateKey {
        #[arg(
            long,
            help = "Print the generated nsec; keep it private and back it up securely"
        )]
        show_secret: bool,
    },
    /// Register a Nostr secret key in the OS credential store.
    Register {
        #[arg(
            help = "Nostr secret key in nsec or 32-byte hexadecimal form",
            conflicts_with = "stdin"
        )]
        secret_key: Option<String>,
        #[arg(long, help = "Read the secret key from standard input")]
        stdin: bool,
    },
    /// Create package metadata for a new project.
    Init {
        #[arg(help = "Directory to write the new manifest into")]
        directory: PathBuf,
        #[arg(long, help = "Package name")]
        name: String,
        #[arg(long, default_value = "0.1.0", help = "Initial package version")]
        version: String,
        #[arg(long, help = "Publisher npub or hexadecimal public key")]
        publisher: String,
        #[arg(long, help = "Target operating system; defaults to the host OS")]
        os: Option<String>,
        #[arg(long, help = "Target architecture; defaults to the host architecture")]
        arch: Option<String>,
        #[arg(
            long,
            help = "Artifact kind, e.g. nix-recipe; os and arch default to any for non-package kinds"
        )]
        kind: Option<String>,
        #[arg(
            long = "fork-of",
            value_name = "PUBLISHER/NAME@RELEASE_ID",
            help = "Record the release this package was forked from"
        )]
        fork_of: Option<String>,
    },
    /// Manage the publishers you trust (`[trust].publishers` in config.toml).
    ///
    /// Publishers can be given as an npub, a hex key, or a NIP-05 name such
    /// as alice@example.com. A name only helps you find the key: npack shows
    /// the resolved npub and stores that, never the name.
    Trust {
        #[command(subcommand)]
        action: TrustAction,
    },
    /// Download, verify, and extract a published package into a directory,
    /// optionally scaffolding a fork of it under your own publisher key.
    Unpack {
        #[arg(help = "[<publisher>/]<name>")]
        package: String,
        #[arg(long, help = "Directory to extract into; must be empty or absent")]
        output: PathBuf,
        #[arg(
            long,
            value_name = "EVENT_ID",
            help = "Pin to this exact release event ID"
        )]
        release: Option<String>,
        #[arg(
            long,
            help = "Platform this machine is (e.g. omamobile); defaults to [install].platform"
        )]
        platform: Option<String>,
        #[arg(long = "relay", help = "Relay URL to query; repeatable")]
        relays: Vec<String>,
        #[arg(
            long = "server",
            help = "Extra Blossom server to try for the artifact; repeatable"
        )]
        servers: Vec<String>,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(
            long = "fork-as",
            value_name = "PUBLISHER",
            help = "Write a manifest so the directory can be repacked and published as your fork"
        )]
        fork_as: Option<String>,
        #[arg(
            long,
            requires = "fork_as",
            help = "Name for the fork; defaults to the original name"
        )]
        name: Option<String>,
    },
    /// Render the complete command reference as a man page
    Man,
    /// Update all installed packages, or install/update one by name from
    /// Nostr when a package is given (aliased as `install-ref`).
    #[command(name = "update", visible_alias = "install-ref")]
    InstallRef {
        #[arg(help = "[<publisher>/]<name>; omit to update every installed package")]
        package: Option<String>,
        #[arg(long = "relay", help = "Relay URL to query; repeatable")]
        relays: Vec<String>,
        #[arg(
            long = "server",
            help = "Blossom server URL to fetch the artifact from; repeatable"
        )]
        servers: Vec<String>,
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "system",
            help = "Install into the current user's ~/.local prefix"
        )]
        user: bool,
        #[arg(
            long,
            conflicts_with = "user",
            help = "Install into the system prefix (the default)"
        )]
        system: bool,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(long, help = "Write the resolved dependency graph to a lockfile")]
        lockfile: Option<PathBuf>,
        #[arg(
            long,
            requires = "lockfile",
            help = "Only install packages pinned in --lockfile, failing if the resolved graph differs"
        )]
        locked: bool,
        #[arg(
            long,
            requires = "locked",
            help = "Use only the lockfile's pinned metadata; never contact relays or Blossom"
        )]
        offline: bool,
        #[arg(
            long = "allow-capability",
            help = "Runtime capability this install may grant (e.g. service-manager, post-install-script); repeatable"
        )]
        allowed_capabilities: Vec<String>,
        #[arg(
            long,
            help = "Platform this machine is (e.g. omamobile); defaults to [install].platform"
        )]
        platform: Option<String>,
        #[arg(long, help = "Report available updates without installing them")]
        check: bool,
        #[arg(
            long,
            requires = "check",
            help = "With --check, send a desktop notification when new updates or revoked packages are found (for a timer)"
        )]
        notify: bool,
    },
    /// Resolve and verify a package's release metadata without installing it.
    ///
    /// Prints the publisher, version, SHA-256, candidate artifact URLs,
    /// declared dependencies and verification outcome as JSON, so that a
    /// declarative package manager (e.g. Nix) can fetch and manage the
    /// artifact itself.
    Resolve {
        #[arg(help = "[<publisher>/]<name>")]
        package: String,
        #[arg(long, help = "Version requirement to resolve, e.g. '>=1.2.0'")]
        requirement: Option<String>,
        #[arg(long = "relay", help = "Relay URL to query; repeatable")]
        relays: Vec<String>,
        #[arg(long, help = "Target operating system; defaults to the host OS")]
        os: Option<String>,
        #[arg(long, help = "Target architecture; defaults to the host architecture")]
        arch: Option<String>,
        #[arg(
            long,
            help = "Platform this machine is (e.g. omamobile); defaults to [install].platform"
        )]
        platform: Option<String>,
        #[arg(
            long = "trusted-publisher",
            help = "Hex pubkey to trust for this operation; repeatable"
        )]
        trusted_publishers: Vec<String>,
        #[arg(long, help = "Nostr pubkey whose NIP-65 relay list should be used")]
        pubkey: Option<String>,
        #[arg(long, help = "Resolve against a pinned entry in this lockfile")]
        lockfile: Option<PathBuf>,
        #[arg(
            long,
            requires = "lockfile",
            help = "Only resolve a version pinned in --lockfile"
        )]
        locked: bool,
        #[arg(
            long,
            help = "Resolve the full dependency closure and print a JSON array"
        )]
        recursive: bool,
        #[arg(
            long,
            value_name = "EVENT_ID",
            conflicts_with_all = ["requirement", "lockfile", "locked", "recursive"],
            help = "Pin to this exact release event ID (64 hex characters)"
        )]
        release: Option<String>,
    },
    /// Build a deterministic .npk archive from a package directory.
    Pack {
        #[arg(help = "Package source directory containing the manifest")]
        source: PathBuf,
        #[arg(long, help = "Path to write the .npk archive to")]
        output: PathBuf,
        #[arg(
            long,
            help = "Fail instead of warning when the package hard-codes install paths"
        )]
        strict: bool,
        #[arg(
            long = "allow-path",
            value_name = "PATH",
            help = "An absolute path (or folder) that is hard-coded on purpose; repeatable. \
                    Packages can also list them in .npack/path-allow.txt"
        )]
        allow_paths: Vec<String>,
    },
    /// Show what npack installed, upgraded, rolled back or removed.
    History {
        #[arg(help = "Only show this package: <publisher>/<name>")]
        package: Option<String>,
        #[arg(
            long,
            default_value_t = 20,
            help = "Show at most this many entries (newest first)"
        )]
        limit: usize,
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(long, conflicts_with = "system", help = "Use the user's prefix")]
        user: bool,
        #[arg(long, conflicts_with = "user", help = "Use the system prefix")]
        system: bool,
    },
    /// Switch an installed package back to the version it replaced.
    ///
    /// Works offline: it reinstalls the previous version's stored archive after
    /// re-checking it against its recorded SHA-256 and the signed release
    /// metadata npack cached when it was installed. Run it again to switch
    /// forward. It does not check whether that version has since been revoked;
    /// `npack update --check` does.
    Rollback {
        #[arg(help = "<publisher>/<name>")]
        package: String,
        #[arg(
            long = "allow-capability",
            help = "Runtime capability this install may grant (e.g. service-manager, post-install-script); repeatable"
        )]
        allowed_capabilities: Vec<String>,
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(long, conflicts_with = "system", help = "Use the user's prefix")]
        user: bool,
        #[arg(long, conflicts_with = "user", help = "Use the system prefix")]
        system: bool,
    },
    /// Remove an installed package.
    Remove {
        #[arg(help = "<publisher>/<name>")]
        package: String,
        #[arg(
            long,
            help = "Package store root; defaults to /var/lib/npack, or ~/.local with --user"
        )]
        store: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "system",
            help = "Remove a package from the user's prefix"
        )]
        user: bool,
        #[arg(
            long,
            conflicts_with = "user",
            help = "Remove a package from the system prefix"
        )]
        system: bool,
    },
    /// Display metadata embedded in an .npk archive.
    Inspect {
        #[arg(help = "Path to the .npk archive")]
        artifact: PathBuf,
    },
    /// Extract the embedded manifest from an .npk archive.
    Manifest {
        #[arg(help = "Path to the .npk archive")]
        artifact: PathBuf,
        #[arg(long, help = "Path to write the extracted manifest JSON to")]
        output: PathBuf,
    },
    /// Generate an AppStream component XML document from an .npk archive's manifest.
    Appstream {
        #[arg(help = "Path to the .npk archive")]
        artifact: PathBuf,
        #[arg(long, help = "Write the AppStream XML to this path instead of stdout")]
        output: Option<PathBuf>,
    },
    /// Run npackd, a local JSON-RPC service over a Unix socket that exposes
    /// package discovery and lifecycle operations. With --web, also serve the
    /// local browser store from an authenticated loopback HTTP listener.
    Daemon {
        #[arg(
            long,
            help = "Unix socket path to listen on; defaults to $XDG_RUNTIME_DIR/npackd.sock (npackd-web.sock with --web), or /run/npackd.sock with --system"
        )]
        socket: Option<PathBuf>,
        #[arg(
            long,
            help = "Run as npackd-system: must run as root, binds a world-connectable socket, and requires PolicyKit authorization from non-root peers for Install/Remove/Update"
        )]
        system: bool,
        #[arg(
            long,
            help = "Serve the local npack web store over loopback (user daemon only)"
        )]
        web: bool,
        #[arg(
            long,
            default_value_t = 8765,
            help = "Loopback web-store port (0 chooses a free port)"
        )]
        web_port: u16,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Manifest {
    publisher: String,
    name: String,
    version: String,
    artifact: PathBuf,
    sha256: String,
    #[serde(default)]
    dependencies: Vec<Dependency>,
    #[serde(default)]
    conflicts: Vec<Dependency>,
    #[serde(default)]
    artifact_event: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default = "default_os")]
    os: String,
    #[serde(default = "default_arch")]
    arch: String,
    #[serde(default = "default_format")]
    format: String,
    /// Platforms this release targets, from repeatable `platform` tags (for
    /// example `omamobile`). Empty means no claim beyond `os`/`arch`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    platforms: Vec<String>,
    /// Optional artifact kind (e.g. `nix-recipe`). Absent or `package` means
    /// an ordinary installable package; any other kind is metadata-only and
    /// is consumed through `npack resolve` by an external tool, never installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    /// Release this one was forked from; provenance only, never trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork_of: Option<ForkOf>,
    #[serde(default)]
    runtime_requires: Vec<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    post_install: Vec<PostInstallAction>,
    #[serde(default)]
    app: AppMetadata,
}

/// Provenance link to the release a recipe or package was forked from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ForkOf {
    publisher: String,
    name: String,
    release: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct AppMetadata {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    icon: Option<PathBuf>,
    #[serde(default)]
    screenshots: Vec<String>,
    #[serde(default)]
    desktop_file: Option<PathBuf>,
    /// Where the icon was published as a stand-alone Blossom blob, so a store
    /// can show it before the package is downloaded. Set by `npack publish`
    /// (and read back from the release event); never written by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon_blob: Option<IconBlob>,
    /// "What's new" for this version, shown by stores next to an update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_notes: Option<String>,
    /// Where to ask for help or report a problem (http or https). Shown as a
    /// link the user chooses to open; never fetched by npack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    support_url: Option<String>,
    /// Size in bytes of the published artifact. Set by `npack publish` from
    /// the file it uploads (and read back from the release event); never
    /// written by hand. The signed SHA-256 stays the authority over the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download_size: Option<u64>,
    /// Total size in bytes of the regular files the package installs. Set by
    /// `npack publish`, like `download_size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installed_size: Option<u64>,
    /// RFC 3339 date this version was released, e.g. "2026-01-15". Optional
    /// because a bare .npk built with `pack` has no release timestamp of its
    /// own; set by publishers who want a `<releases>` entry in the generated
    /// AppStream metadata.
    #[serde(default)]
    release_date: Option<String>,
    /// Extensible per-install value descriptors. Type identifiers are
    /// namespaced; npack transports descriptors without executing validators.
    #[serde(default)]
    install_inputs: Vec<InstallInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct InstallInput {
    id: String,
    value_type: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    sensitive: bool,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    constraints: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct VerificationResult {
    release_signature_valid: bool,
    artifact_event_signature_valid: bool,
    release_event_is_v1: bool,
    publisher_trusted: bool,
    revoked: bool,
}

#[derive(Debug, Serialize)]
struct ResolvedRelease {
    publisher: String,
    name: String,
    version: String,
    sha256: String,
    os: String,
    arch: String,
    format: String,
    platforms: Vec<String>,
    kind: Option<String>,
    fork_of: Option<ForkOf>,
    artifact_urls: Vec<String>,
    dependencies: Vec<Dependency>,
    conflicts: Vec<Dependency>,
    runtime_requires: Vec<String>,
    provides: Vec<String>,
    install_inputs: Vec<InstallInput>,
    release_event_id: String,
    artifact_event_id: String,
    /// Store-listing metadata published with the release, already sanitised.
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<AppListing>,
    /// What installing does (post-install actions, requirements, source),
    /// read from the signed event, for an install confirmation to show.
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<ReleaseDetails>,
    verification: VerificationResult,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PostInstallAction {
    action: String,
    path: PathBuf,
}

fn default_os() -> String {
    "any".into()
}
fn default_arch() -> String {
    "any".into()
}
fn default_format() -> String {
    "npk".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Dependency {
    #[serde(default)]
    publisher: Option<String>,
    name: String,
    requirement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct InstalledPackage {
    publisher: String,
    name: String,
    version: String,
    sha256: String,
    artifact: PathBuf,
    #[serde(default = "default_format")]
    format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_id: Option<String>,
    #[serde(default)]
    dependencies: Vec<Dependency>,
    #[serde(default)]
    conflicts: Vec<Dependency>,
    #[serde(default)]
    files: Vec<PathBuf>,
    #[serde(default)]
    runtime_requires: Vec<String>,
    #[serde(default)]
    provides: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = match load_config() {
        Ok(config) => config,
        // `npack doctor` exists to explain exactly this problem, so it carries
        // on with built-in settings and reports the broken file itself.
        Err(_) if matches!(cli.command, Command::Doctor { .. }) => {
            let mut fallback = Config::default();
            fallback.apply_defaults();
            fallback
        }
        Err(error) => return Err(error),
    };
    match cli.command {
        Command::Hash { artifact } => println!("{}", hash_file(&artifact)?),
        Command::Verify { target } => {
            let package = if target.extension().and_then(|ext| ext.to_str()) == Some("npk") {
                load_embedded_manifest(&target)?
            } else {
                load_manifest(&target)?
            };
            verify_manifest(&package, &target)?;
            println!(
                "verified {}/{} {}",
                package.publisher, package.name, package.version
            );
        }
        Command::Install {
            target,
            store,
            user,
            system,
            allowed_capabilities,
            relays,
            trusted_publishers,
            pubkey,
            lockfile,
            locked,
            offline,
            servers,
        } => {
            let path = Path::new(&target);
            if path.exists() {
                let package = if path.extension().and_then(|ext| ext.to_str()) == Some("npk") {
                    load_embedded_manifest(path)?
                } else {
                    load_manifest(path)?
                };
                verify_manifest(&package, path)?;
                let installed = install_with_capabilities(
                    &package,
                    path,
                    store.as_deref(),
                    user || (!system && config.install.user),
                    &allowed_capabilities,
                )?;
                println!(
                    "{} {}/{} {}",
                    green("installed"),
                    display_publisher(&installed.publisher),
                    installed.name,
                    installed.version
                );
            } else {
                install_remote_command(
                    &target,
                    None,
                    relays,
                    servers,
                    store,
                    user,
                    system,
                    trusted_publishers,
                    pubkey,
                    lockfile,
                    locked,
                    offline,
                    allowed_capabilities,
                    None,
                    &config,
                    None,
                )
                .await?;
            }
        }
        Command::List {
            store,
            user,
            system,
            provides,
            json,
        } => {
            let user = user || (!system && config.install.user);
            let mut packages = installed_packages(Some(&install_paths(store.as_deref(), user).0))?;
            if let Some(capability) = provides {
                packages.retain(|package| {
                    package
                        .provides
                        .iter()
                        .any(|provided| provided == &capability)
                });
            }
            if json {
                println!("{}", serde_json::to_string(&packages)?);
            } else {
                for package in packages {
                    println!(
                        "{}/{} {}",
                        display_publisher(&package.publisher),
                        package.name,
                        package.version
                    );
                }
            }
        }
        Command::Doctor {
            store,
            user,
            system,
            offline,
            json,
        } => {
            let healthy = doctor_command(
                store.as_deref(),
                user || (!system && config.install.user),
                offline,
                json,
            )
            .await?;
            if !healthy {
                std::process::exit(1);
            }
        }
        Command::VerifyInstalled {
            store,
            user,
            system,
        } => {
            verify_installed(store.as_deref(), user || (!system && config.install.user))?;
        }
        Command::ReleaseEvent {
            manifest,
            secret_key,
            created_at,
        } => {
            let secret_key = resolve_secret_key(secret_key.as_deref())?;
            let package = load_manifest(&manifest)?;
            verify_manifest(&package, &manifest)?;
            let timestamp = if created_at == 0 {
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()
            } else {
                created_at
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&sign_release_event(
                    &package,
                    &secret_key,
                    timestamp
                )?)?
            );
        }
        Command::VerifyEvent { event, manifest } => {
            let package = load_manifest(&manifest)?;
            let event_json =
                fs::read(&event).with_context(|| format!("reading event {}", event.display()))?;
            let nostr_event: Event =
                serde_json::from_slice(&event_json).context("parsing Nostr event JSON")?;
            verify_release_event(&nostr_event, &package)?;
            println!(
                "verified release event {} for {}/{} {}",
                nostr_event.id,
                display_publisher(&package.publisher),
                package.name,
                package.version
            );
        }
        Command::RevokeEvent {
            event,
            secret_key,
            reason,
            created_at,
        } => {
            let secret_key = resolve_secret_key(secret_key.as_deref())?;
            let event_json = fs::read(&event)?;
            let release: Event = serde_json::from_slice(&event_json)?;
            let timestamp = if created_at == 0 {
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()
            } else {
                created_at
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&sign_revocation_event(
                    &release,
                    &secret_key,
                    &reason,
                    timestamp,
                )?)?
            );
        }
        Command::Search {
            query,
            relays,
            trusted_publishers,
            pubkey,
            refresh,
            kind,
            platform,
            no_cache,
            store,
            category,
            uncategorised,
            sort,
            limit,
            provides,
            json,
        } => {
            let relays = normalize_relays(relays, &config);
            let trusted_publishers = configured_publishers(trusted_publishers, &config)?;
            let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
            let root = store.unwrap_or_else(default_store);
            let options = SearchOptions {
                category,
                uncategorised,
                sort: SearchSort::parse(sort.as_deref())?,
                limit,
                offset: 0,
                provides,
            };
            search_releases(
                &query,
                &relays,
                &trusted_publishers,
                pubkey.as_deref(),
                refresh,
                no_cache,
                kind.as_deref(),
                platform.as_deref(),
                &options,
                &root,
                json,
            )
            .await?
        }
        Command::Categories {
            relays,
            refresh,
            all_platforms,
            store,
        } => {
            let relays = normalize_relays(relays, &config);
            let pubkey = config.identity.pubkey.clone();
            let root = store.unwrap_or_else(default_store);
            let mut results = search_matching_releases(
                "",
                &relays,
                &[],
                pubkey.as_deref(),
                refresh,
                false,
                &root,
            )
            .await?;
            if !all_platforms {
                results.retain(|result| result.compatible);
            }
            let counts = category_counts(&results);
            if counts.is_empty() {
                println!("No categories listed in the catalogue.");
            }
            for (category, count) in counts {
                println!("{category} ({count})");
            }
            let uncategorised = uncategorised_count(&results);
            if uncategorised > 0 {
                println!(
                    "(uncategorised) ({uncategorised}); list them with `npack search --uncategorised`"
                );
            }
        }
        Command::Refresh {
            relays,
            pubkey,
            store,
        } => {
            let relays = configured_relays(relays, &config)?;
            let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
            let root = store.unwrap_or_else(default_store);
            refresh_command(&relays, pubkey.as_deref(), &root).await?
        }
        Command::Info {
            reference,
            trusted_publishers,
            store,
        } => {
            let trusted_publishers = configured_publishers(trusted_publishers, &config)?;
            let root = store.unwrap_or_else(default_store);
            info_command(&reference, &trusted_publishers, &root)?
        }
        Command::Fetch {
            sha256,
            server,
            output,
        } => {
            let servers = server
                .into_iter()
                .chain(config.storage.blossom.iter().cloned())
                .collect::<Vec<_>>();
            fetch_blob(&sha256, &servers, &output).await?
        }
        Command::Publish {
            manifest,
            secret_key,
            relays,
            servers,
            artifact_urls,
            icon_url,
            pubkey,
        } => {
            let secret_key = resolve_secret_key(secret_key.as_deref())?;
            let relays = configured_relays(relays, &config)?;
            // Unlike install/update, publishing with no Blossom server at
            // all is valid here as long as --artifact-url makes up for
            // it -- configured_servers() itself always errors on empty,
            // so its result is only used when non-fatal, same as the
            // install-side `.unwrap_or_default()` callers.
            let servers = publish_servers(servers, &artifact_urls, &config);
            publish_release(
                &manifest,
                &secret_key,
                &relays,
                &servers,
                &artifact_urls,
                icon_url.as_deref(),
                pubkey.or_else(|| config.identity.pubkey.clone()).as_deref(),
            )
            .await?
        }
        Command::Announce {
            content,
            secret_key,
            relays,
            release_event,
            pubkey,
        } => {
            let secret_key = resolve_secret_key(secret_key.as_deref())?;
            let relays = configured_relays(relays, &config)?;
            publish_announcement(
                content.as_deref(),
                release_event.as_deref(),
                &secret_key,
                &relays,
                pubkey.or_else(|| config.identity.pubkey.clone()).as_deref(),
            )
            .await?
        }
        Command::GenerateKey { show_secret } => generate_and_register_key(show_secret)?,
        Command::Register { secret_key, stdin } => {
            let secret_key = if stdin {
                let mut secret_key = String::new();
                io::stdin().read_to_string(&mut secret_key)?;
                secret_key.trim().to_owned()
            } else {
                match secret_key {
                    Some(secret_key) => secret_key,
                    None => rpassword::prompt_password("Nostr secret key: ")?,
                }
            };
            register_secret_key(&secret_key)?;
        }
        Command::Init {
            directory,
            name,
            version,
            publisher,
            os,
            arch,
            kind,
            fork_of,
        } => {
            let portable = kind.as_deref().is_some_and(|kind| kind != "package");
            let default_os = if portable { "any" } else { OS };
            let default_arch = if portable { "any" } else { ARCH };
            init_package(
                &directory,
                &name,
                &version,
                &publisher,
                os.as_deref().unwrap_or(default_os),
                arch.as_deref().unwrap_or(default_arch),
                kind,
                fork_of.as_deref().map(parse_fork_reference).transpose()?,
            )?
        }
        Command::Unpack {
            package,
            output,
            release,
            platform,
            relays,
            servers,
            trusted_publishers,
            pubkey,
            fork_as,
            name,
        } => {
            unpack_command(
                &package,
                &output,
                release,
                relays,
                servers,
                trusted_publishers,
                pubkey,
                fork_as,
                name,
                platform,
                &config,
            )
            .await?
        }
        Command::Man => {
            let command = Cli::command();
            Man::new(command).render(&mut io::stdout())?;
        }
        Command::InstallRef {
            package,
            relays,
            servers,
            store,
            user,
            system,
            trusted_publishers,
            pubkey,
            lockfile,
            locked,
            offline,
            allowed_capabilities,
            platform,
            check,
            notify,
        } => {
            if check && notify {
                notify_updates_command(package, relays, store, user, system, platform, &config)
                    .await?
            } else if check {
                check_updates_command(
                    package,
                    relays,
                    store,
                    user,
                    system,
                    trusted_publishers,
                    pubkey,
                    platform,
                    &config,
                )
                .await?
            } else if let Some(package) = package {
                install_remote_command(
                    &package,
                    None,
                    relays,
                    servers,
                    store,
                    user,
                    system,
                    trusted_publishers,
                    pubkey,
                    lockfile,
                    locked,
                    offline,
                    allowed_capabilities,
                    platform,
                    &config,
                    None,
                )
                .await?
            } else {
                update_all_command(
                    relays,
                    servers,
                    store,
                    user,
                    system,
                    trusted_publishers,
                    pubkey,
                    allowed_capabilities,
                    platform,
                    &config,
                )
                .await?
            }
        }
        Command::Resolve {
            package,
            requirement,
            relays,
            os,
            arch,
            platform,
            trusted_publishers,
            pubkey,
            lockfile,
            locked,
            recursive,
            release,
        } => {
            resolve_command(
                &package,
                requirement,
                relays,
                os,
                arch,
                platform,
                trusted_publishers,
                pubkey,
                lockfile,
                locked,
                recursive,
                release,
                &config,
            )
            .await?
        }
        Command::Pack {
            source,
            output,
            strict,
            allow_paths,
        } => pack_with_path_checks(&source, &output, strict, &allow_paths)?,
        Command::History {
            package,
            limit,
            store,
            user,
            system,
        } => history_command(
            package.as_deref(),
            limit,
            store.as_deref(),
            user || (!system && config.install.user),
        )?,
        Command::Rollback {
            package,
            allowed_capabilities,
            store,
            user,
            system,
        } => {
            let (from, to) = rollback_package_at(
                &package,
                store.as_deref(),
                user || (!system && config.install.user),
                &allowed_capabilities,
            )?;
            println!(
                "{} {package} {} -> {}",
                green("rolled back"),
                from.version,
                to.version
            );
            println!(
                "Run `npack update --check` to confirm {} has not been revoked.",
                to.version
            );
        }
        Command::Remove {
            package,
            store,
            user,
            system,
        } => remove_package_at(
            &package,
            store.as_deref(),
            user || (!system && config.install.user),
        )?,
        Command::Inspect { artifact } => inspect_artifact(&artifact)?,
        Command::Manifest { artifact, output } => write_manifest(&artifact, &output)?,
        Command::Appstream { artifact, output } => appstream_command(&artifact, output.as_deref())?,
        Command::Trust { action } => trust_command(action, &config).await?,
        Command::Daemon {
            socket,
            system,
            web,
            web_port,
        } => {
            let role = if system {
                if current_uid() != Some(0) {
                    bail!("`npack daemon --system` must run as root");
                }
                DaemonRole::System
            } else {
                DaemonRole::User
            };
            run_daemon(socket, config, role, web, web_port).await?
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn install_remote_command(
    package: &str,
    requirement: Option<String>,
    relays: Vec<String>,
    servers: Vec<String>,
    store: Option<PathBuf>,
    user: bool,
    system: bool,
    trusted_publishers: Vec<String>,
    pubkey: Option<String>,
    lockfile: Option<PathBuf>,
    locked: bool,
    offline: bool,
    allowed_capabilities: Vec<String>,
    platform: Option<String>,
    config: &Config,
    control: Option<Arc<TransactionControl>>,
) -> Result<()> {
    let relays = if offline {
        Vec::new()
    } else {
        configured_relays(relays, config)?
    };
    let trusted_publishers = configured_publishers(trusted_publishers, config)?;
    let servers = configured_servers(servers, config)?;
    let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
    let platform = platform.or_else(|| config.install.platform.clone());
    let locked_packages = if locked || offline {
        Some(load_lockfile(
            lockfile
                .as_deref()
                .context("--locked/--offline requires --lockfile")?,
        )?)
    } else {
        None
    };
    let (publisher, name) = package
        .split_once('/')
        .map_or((None, package), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });
    install_ref(
        name,
        publisher,
        InstallRefOptions {
            relays: &relays,
            store: store.as_deref(),
            user: user || (!system && config.install.user),
            trusted_publishers: &trusted_publishers,
            user_pubkey: pubkey.as_deref(),
            lockfile: lockfile.as_deref(),
            locked_packages: locked_packages.as_ref(),
            blossom_servers: &servers,
            allowed_capabilities: &allowed_capabilities,
            allow_post_install_from_trusted: config.install.allow_post_install_from_trusted,
            platform: platform.as_deref(),
            offline,
            control,
        },
        requirement,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn update_all_command(
    relays: Vec<String>,
    servers: Vec<String>,
    store: Option<PathBuf>,
    user: bool,
    system: bool,
    trusted_publishers: Vec<String>,
    pubkey: Option<String>,
    allowed_capabilities: Vec<String>,
    platform: Option<String>,
    config: &Config,
) -> Result<()> {
    let use_user = user || (!system && config.install.user);
    let root = install_paths(store.as_deref(), use_user).0;
    let mut installed = installed_packages(Some(&root))?;
    installed.sort_by(|left, right| {
        installed_package_reference(left).cmp(&installed_package_reference(right))
    });
    if installed.is_empty() {
        println!("No installed packages to update.");
        return Ok(());
    }

    let mut updated = 0;
    for package in installed {
        let reference = installed_package_reference(&package);
        println!("Checking {reference} {}...", package.version);
        let result = install_remote_command(
            &reference,
            Some(format!(">{}", package.version)),
            relays.clone(),
            servers.clone(),
            store.clone(),
            user,
            system,
            trusted_publishers.clone(),
            pubkey.clone(),
            None,
            false,
            false,
            allowed_capabilities.clone(),
            platform.clone(),
            config,
            None,
        )
        .await;
        match result {
            Ok(()) => updated += 1,
            Err(error)
                if error.to_string()
                    == format!("no verified release found for {}", package.name) =>
            {
                println!("  {}", green("up to date"));
            }
            Err(error) => return Err(error),
        }
    }
    println!("Updated {updated} package(s).");
    Ok(())
}

/// Reports available updates without downloading or installing anything.
/// Mirrors `update_all_command`'s per-package release selection, but resolves
/// metadata only (via `resolve_release`) instead of installing.
#[allow(clippy::too_many_arguments)]
async fn check_updates_command(
    package: Option<String>,
    relays: Vec<String>,
    store: Option<PathBuf>,
    user: bool,
    system: bool,
    trusted_publishers: Vec<String>,
    pubkey: Option<String>,
    platform: Option<String>,
    config: &Config,
) -> Result<()> {
    let relays = configured_relays(relays, config)?;
    let trusted_publishers = configured_publishers(trusted_publishers, config)?;
    let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
    let platform = platform.or_else(|| config.install.platform.clone());
    let use_user = user || (!system && config.install.user);
    let root = install_paths(store.as_deref(), use_user).0;
    let package_filter = package.clone();
    let client = Client::default();
    for relay in &relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    add_user_relays(&client, pubkey.as_deref()).await?;

    let result = if let Some(package) = package {
        let (publisher, name) = package
            .split_once('/')
            .map_or((None, package.as_str()), |(publisher, name)| {
                (Some(normalize_publisher_reference(publisher)), name)
            });
        let installed = installed_packages(Some(&root))?;
        let installed_match = installed.iter().find(|candidate| {
            candidate.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| candidate.publisher == publisher)
        });
        let requirement = installed_match.map(|package| format!(">{}", package.version));
        check_single_update(
            &client,
            &root,
            name,
            publisher.as_deref(),
            requirement.as_deref(),
            &trusted_publishers,
            installed_match,
            platform.as_deref(),
        )
        .await
        .map(usize::from)
    } else {
        let mut installed = installed_packages(Some(&root))?;
        installed.sort_by(|left, right| {
            installed_package_reference(left).cmp(&installed_package_reference(right))
        });
        if installed.is_empty() {
            println!("No installed packages.");
            Ok(0)
        } else {
            let mut available = 0;
            let mut outcome = Ok(());
            for package in &installed {
                let requirement = format!(">{}", package.version);
                match check_single_update(
                    &client,
                    &root,
                    &package.name,
                    Some(package.publisher.as_str()),
                    Some(&requirement),
                    &trusted_publishers,
                    Some(package),
                    platform.as_deref(),
                )
                .await
                {
                    Ok(true) => available += 1,
                    Ok(false) => {}
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            outcome.map(|()| available)
        }
    };
    let mut installed = installed_packages(Some(&root)).unwrap_or_default();
    if let Some(package) = &package_filter {
        let (publisher, name) = package
            .split_once('/')
            .map_or((None, package.as_str()), |(publisher, name)| {
                (Some(normalize_publisher_reference(publisher)), name)
            });
        installed.retain(|candidate| {
            candidate.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| candidate.publisher == publisher)
        });
    }
    let revocations = fetch_revocation_events(&client, &installed).await;
    client.disconnect().await;
    let available = result?;
    for package in &installed {
        if let Some(reason) = installed_revocation_reason(package, &revocations) {
            println!(
                "{} {} {}: {reason}",
                red("[REVOKED]"),
                installed_package_reference(package),
                package.version
            );
        }
    }
    if available > 0 {
        println!("{available} update(s) {}.", yellow("available"));
    } else {
        println!("Everything is {}.", green("up to date"));
    }
    Ok(())
}

/// A desktop notification about updates or revocations.
#[derive(Debug, PartialEq, Eq)]
struct UpdateNotice {
    title: String,
    body: String,
    urgent: bool,
}

/// One line per thing worth telling the user about, e.g. `update hello 1.0.0 -> 1.1.0`.
fn update_items(statuses: &[UpdateStatus]) -> Vec<String> {
    let mut items = Vec::new();
    for status in statuses {
        if status.revoked.is_some() {
            items.push(format!(
                "revoked {} {}",
                status.reference, status.current_version
            ));
        }
        if let Some(available) = &status.available_version {
            items.push(format!(
                "update {} {} -> {available}",
                status.reference, status.current_version
            ));
        }
    }
    items.sort();
    items
}

/// What to tell the user, given what was already announced last time. Only
/// something not announced before triggers a notification, so a daily timer
/// does not repeat itself until the situation changes. Returns the notice (if
/// any) and the record of what is now outstanding.
fn update_notice(
    statuses: &[UpdateStatus],
    previously_announced: &str,
) -> (Option<UpdateNotice>, String) {
    let items = update_items(statuses);
    let record = items.join("\n");
    let seen: HashSet<&str> = previously_announced.lines().collect();
    if items.iter().all(|item| seen.contains(item.as_str())) {
        return (None, record);
    }
    let revoked: Vec<&UpdateStatus> = statuses.iter().filter(|s| s.revoked.is_some()).collect();
    let updates: Vec<&UpdateStatus> = statuses
        .iter()
        .filter(|s| s.available_version.is_some())
        .collect();
    let name = |reference: &str| reference.rsplit('/').next().unwrap_or(reference).to_owned();
    let mut lines = Vec::new();
    for status in &revoked {
        lines.push(format!(
            "{} {} was revoked by its publisher: {}",
            name(&status.reference),
            status.current_version,
            status.revoked.as_deref().unwrap_or("revoked")
        ));
    }
    for status in &updates {
        lines.push(format!(
            "{} {} -> {}",
            name(&status.reference),
            status.current_version,
            status.available_version.as_deref().unwrap_or("?")
        ));
    }
    let extra = lines.len().saturating_sub(8);
    lines.truncate(8);
    if extra > 0 {
        lines.push(format!("and {extra} more"));
    }
    let title = if revoked.is_empty() {
        format!("{} software update(s) available", updates.len())
    } else {
        format!(
            "{} installed package(s) revoked by their publisher",
            revoked.len()
        )
    };
    (
        Some(UpdateNotice {
            title,
            body: lines.join("\n"),
            urgent: !revoked.is_empty(),
        }),
        record,
    )
}

/// Escapes the markup notification daemons interpret in message bodies.
fn escape_notification_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn send_desktop_notification(notice: &UpdateNotice) -> Result<()> {
    let status = std::process::Command::new("notify-send")
        .arg("--app-name=npack")
        .arg("--icon=system-software-update")
        .arg(if notice.urgent {
            "--urgency=critical"
        } else {
            "--urgency=normal"
        })
        .arg("--")
        .arg(escape_notification_markup(&notice.title))
        .arg(escape_notification_markup(&notice.body))
        .status()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                anyhow!("notify-send not found; install libnotify (libnotify-bin) for desktop notifications")
            } else {
                anyhow!("running notify-send: {error}")
            }
        })?;
    if !status.success() {
        bail!("notify-send exited with {status}");
    }
    Ok(())
}

/// `npack update --check --notify`: check for updates and revocations and, if
/// there is something not already announced, send a desktop notification.
/// Meant to be run by a timer (see `packaging/npack-update-check.timer`).
async fn notify_updates_command(
    package: Option<String>,
    relays: Vec<String>,
    store: Option<PathBuf>,
    user: bool,
    system: bool,
    platform: Option<String>,
    config: &Config,
) -> Result<()> {
    let store = store.or_else(|| system.then(default_system_store));
    let use_user = user || (!system && config.install.user);
    let root = install_paths(store.as_deref(), use_user).0;
    let statuses = check_updates_core(
        config,
        CheckUpdatesParams {
            package,
            relay: relays,
            user: use_user,
            store,
            platform,
            ..CheckUpdatesParams::default()
        },
    )
    .await?;
    for status in &statuses {
        if let Some(reason) = &status.revoked {
            println!(
                "{} {} {}: {reason}",
                red("[REVOKED]"),
                status.reference,
                status.current_version
            );
        }
        if let Some(available) = &status.available_version {
            println!(
                "{} {} -> {available} {}",
                status.reference,
                status.current_version,
                yellow("available")
            );
        }
    }
    let record_path = root.join("update-notified.txt");
    let previous = fs::read_to_string(&record_path).unwrap_or_default();
    let (notice, record) = update_notice(&statuses, &previous);
    if let Some(notice) = notice {
        send_desktop_notification(&notice)?;
    }
    // Only recorded once the notification went out, so a failure retries.
    if record != previous {
        fs::create_dir_all(&root)?;
        fs::write(&record_path, record)?;
    }
    Ok(())
}

/// Checks a single package for an available update and prints its status.
/// Returns `true` when a newer verified release exists.
#[allow(clippy::too_many_arguments)]
async fn check_single_update(
    client: &Client,
    root: &Path,
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    installed: Option<&InstalledPackage>,
    platform: Option<&str>,
) -> Result<bool> {
    let reference = installed.map_or_else(
        || {
            publisher.map_or_else(
                || name.to_owned(),
                |publisher| format!("{}/{name}", display_publisher(publisher)),
            )
        },
        installed_package_reference,
    );
    match resolve_release(
        client,
        root,
        name,
        publisher,
        requirement,
        trusted_publishers,
        None,
        OS,
        ARCH,
        platform,
    )
    .await
    {
        Ok(resolved) => {
            match installed {
                Some(package) => {
                    println!(
                        "{reference} {} -> {} {}",
                        package.version,
                        resolved.version,
                        yellow("available")
                    )
                }
                None => println!("{reference} {} {}", resolved.version, yellow("available")),
            }
            Ok(true)
        }
        Err(error) if error.to_string() == format!("no verified release found for {name}") => {
            match installed {
                Some(package) => {
                    println!("{reference} {} {}", package.version, green("up to date"))
                }
                None => return Err(error),
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

async fn connect_with_timeout(client: &Client) -> Result<()> {
    let wait = std::time::Duration::from_secs(NETWORK_TIMEOUT_SECS);
    tokio::time::timeout(wait, client.connect())
        .await
        .context("timed out connecting to configured Nostr relays")?;
    // `connect` only starts the connections and returns at once, so an
    // unreachable relay does not fail here: it just answers every question
    // with nothing, which looks like "no updates" or "no software". Wait for
    // at least one relay to actually connect, and say so when none does.
    if client.relays().await.is_empty() {
        return Ok(());
    }
    let started = Instant::now();
    loop {
        let connected = client
            .relays()
            .await
            .values()
            .any(|relay| relay.status() == RelayStatus::Connected);
        if connected {
            return Ok(());
        }
        if started.elapsed() >= wait {
            bail!("timed out connecting to configured Nostr relays");
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

const KEYRING_SERVICE: &str = "npack";
const KEYRING_ACCOUNT: &str = "publisher";

fn publisher_keyring_entry() -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .context("opening the npack OS credential-store entry")
}

fn register_secret_key(secret_key: &str) -> Result<()> {
    let keys = Keys::parse(secret_key).context("secret key must be hex or nsec")?;
    publisher_keyring_entry()?
        .set_password(secret_key)
        .context("storing the publisher key in the OS credential store")?;
    println!(
        "registered publisher {}",
        display_publisher(&keys.public_key().to_hex())
    );
    Ok(())
}

fn generate_and_register_key(show_secret: bool) -> Result<()> {
    let keys = Keys::generate();
    let secret_key = keys.secret_key().to_bech32()?;
    register_secret_key(&secret_key)?;
    if show_secret {
        println!("nsec: {secret_key}");
    } else {
        eprintln!("secret key stored in the OS credential store; use --show-secret to display it");
    }
    Ok(())
}

fn resolve_secret_key(cli_secret_key: Option<&str>) -> Result<String> {
    if let Some(secret_key) = cli_secret_key {
        return Ok(secret_key.to_owned());
    }
    publisher_keyring_entry()?
        .get_password()
        .context("no --secret-key supplied and no registered publisher key was found")
}

#[allow(clippy::too_many_arguments)]
fn init_package(
    directory: &Path,
    name: &str,
    version: &str,
    publisher: &str,
    os: &str,
    arch: &str,
    kind: Option<String>,
    fork_of: Option<ForkOf>,
) -> Result<()> {
    validate_package_name(name, "package name")?;
    if let Some(kind) = &kind {
        validate_artifact_kind(kind)?;
    }
    Version::parse(version).context("package version must be valid SemVer")?;
    if publisher.is_empty()
        || publisher.contains('/')
        || publisher.contains('\\')
        || publisher == "."
        || publisher == ".."
    {
        bail!("publisher must be a single safe path component");
    }
    if os.is_empty() || os.chars().any(char::is_control) {
        bail!("target OS must not be empty or contain control characters");
    }
    if arch.is_empty() || arch.chars().any(char::is_control) {
        bail!("target architecture must not be empty or contain control characters");
    }
    let metadata_dir = directory.join(".npack");
    let manifest_path = metadata_dir.join("manifest.json");
    if manifest_path.exists() {
        bail!(
            "package manifest already exists: {}",
            manifest_path.display()
        );
    }
    fs::create_dir_all(&metadata_dir)?;
    let manifest = Manifest {
        app: AppMetadata::default(),
        publisher: publisher.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        artifact: format!("{name}-{version}-{os}-{arch}.npk").into(),
        sha256: String::new(),
        dependencies: vec![],
        conflicts: vec![],
        artifact_event: None,
        repo: None,
        commit: None,
        os: os.into(),
        arch: arch.into(),
        format: "npk".into(),
        platforms: vec![],
        kind,
        fork_of,
        runtime_requires: vec![],
        provides: vec![],
        post_install: vec![],
    };
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    let recipe = directory.join("default.nix");
    if manifest.kind.as_deref() == Some("nix-recipe") && !recipe.exists() {
        fs::write(
            &recipe,
            format!(
                "# npack Nix recipe: a callPackage-style function evaluated and built by Nix.\n\
                 {{ stdenv, fetchurl }}:\n\
                 stdenv.mkDerivation {{\n  pname = \"{name}\";\n  version = \"{version}\";\n  \
                 src = fetchurl {{\n    url = \"https://example.com/{name}-{version}.tar.gz\";\n    \
                 hash = \"\";\n  }};\n}}\n"
            ),
        )?;
        println!("created recipe template {}", recipe.display());
    }
    println!("created package scaffold at {}", directory.display());
    println!(
        "add payload files, then run: npack pack {} --output {}",
        directory.display(),
        manifest.artifact.display()
    );
    println!(
        "set app.icon (a package-relative path) in {} to carry a logo in the archive",
        manifest_path.display()
    );
    Ok(())
}

/// Where to try fetching an artifact's bytes from: a specific URL, used
/// exactly as given, or a Blossom server origin, resolved against the
/// expected SHA-256 (BUD-01: `{origin}/{sha256}`) at fetch time.
enum DownloadTarget {
    Direct(Url),
    BlossomOrigin(Url),
}

/// Candidate download targets for an artifact's URLs. Each URL is tried
/// both ways: directly, since the protocol doc says "Its URL tags
/// identify candidate download locations" -- not necessarily a Blossom
/// server -- and as a Blossom origin, the pre-existing behavior. This
/// adds no risk: `download_matching_blob` still verifies every
/// candidate's bytes against the signed SHA-256 before accepting them,
/// so an extra attempt that doesn't match is simply skipped. It only
/// adds availability: a `.npk` hosted at a fixed URL (a GitHub raw file
/// or release asset, an S3 object, a plain web server) now works the
/// same way a Blossom-uploaded one already did, and existing
/// Blossom-only releases are unaffected (their origin-form candidate is
/// unchanged).
fn artifact_download_targets(urls: &[String]) -> Vec<DownloadTarget> {
    let mut targets = Vec::new();
    for url in urls {
        let Ok(direct) = Url::parse(url) else {
            continue;
        };
        let mut origin = direct.clone();
        origin.set_path("/");
        origin.set_query(None);
        origin.set_fragment(None);
        targets.push(DownloadTarget::Direct(direct));
        targets.push(DownloadTarget::BlossomOrigin(origin));
    }
    targets
}

#[allow(clippy::too_many_arguments)]
async fn unpack_command(
    package: &str,
    output: &Path,
    release: Option<String>,
    relays: Vec<String>,
    servers: Vec<String>,
    trusted_publishers: Vec<String>,
    pubkey: Option<String>,
    fork_as: Option<String>,
    new_name: Option<String>,
    platform: Option<String>,
    config: &Config,
) -> Result<()> {
    if output.exists() && output.read_dir()?.next().is_some() {
        bail!("output directory {} is not empty", output.display());
    }
    let platform = platform.or_else(|| config.install.platform.clone());
    let release = release
        .map(|id| {
            id.parse::<EventId>()
                .context("--release must be a 64-character hex event ID")
        })
        .transpose()?;
    if let Some(name) = &new_name {
        validate_package_name(name, "fork name")?;
    }
    let relays = configured_relays(relays, config)?;
    let trusted_publishers = configured_publishers(trusted_publishers, config)?;
    let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
    let (publisher, name) = package
        .split_once('/')
        .map_or((None, package), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });
    let client = Client::default();
    for relay in &relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    add_user_relays(&client, pubkey.as_deref()).await?;
    let root = default_store();
    fs::create_dir_all(&root)?;
    let resolved = if let Some(release_id) = release {
        resolve_pinned_release(
            &client,
            &root,
            release_id,
            name,
            publisher.as_deref(),
            &trusted_publishers,
            OS,
            ARCH,
        )
        .await
    } else {
        resolve_release(
            &client,
            &root,
            name,
            publisher.as_deref(),
            None,
            &trusted_publishers,
            None,
            OS,
            ARCH,
            platform.as_deref(),
        )
        .await
    };
    client.disconnect().await;
    let resolved = resolved?;
    if resolved.format != "npk" {
        bail!(
            "only .npk artifacts can be unpacked, found {}",
            resolved.format
        );
    }
    let expected: Sha256Hash = resolved.sha256.parse()?;
    let mut candidates = artifact_download_targets(&resolved.artifact_urls);
    for server in configured_servers(servers, config).unwrap_or_default() {
        candidates.push(DownloadTarget::BlossomOrigin(Url::parse(&server)?));
    }
    let bar = download_progress_bar(format!(
        "Downloading {} {}",
        resolved.name, resolved.version
    ));
    let bytes = download_matching_blob(&candidates, expected, &bar).await;
    bar.finish_and_clear();
    let bytes = bytes.context("no artifact mirror returned the expected SHA-256")?;
    let downloads = root.join("downloads");
    fs::create_dir_all(&downloads)?;
    let archive = downloads.join(format!("{}.npk", resolved.sha256));
    fs::write(&archive, &bytes)?;
    extract_npk(&archive, output)?;
    println!(
        "unpacked {}/{} {} ({}) to {}",
        display_publisher(&resolved.publisher),
        resolved.name,
        resolved.version,
        resolved.release_event_id,
        output.display()
    );
    let Some(fork_publisher) = fork_as else {
        return Ok(());
    };
    let embedded = output.join(".npack/manifest.json");
    let mut manifest = if embedded.is_file() {
        serde_json::from_slice::<Manifest>(&fs::read(&embedded)?)
            .context("parsing embedded .npack/manifest.json")?
    } else {
        Manifest {
            app: AppMetadata {
                install_inputs: resolved.install_inputs.clone(),
                ..AppMetadata::default()
            },
            publisher: String::new(),
            name: String::new(),
            version: resolved.version.clone(),
            artifact: PathBuf::new(),
            sha256: String::new(),
            dependencies: resolved.dependencies.clone(),
            conflicts: resolved.conflicts.clone(),
            artifact_event: None,
            repo: None,
            commit: None,
            os: resolved.os.clone(),
            arch: resolved.arch.clone(),
            format: resolved.format.clone(),
            platforms: resolved.platforms.clone(),
            kind: resolved.kind.clone(),
            fork_of: None,
            runtime_requires: resolved.runtime_requires.clone(),
            provides: resolved.provides.clone(),
            post_install: vec![],
        }
    };
    manifest.publisher = fork_publisher;
    manifest.name = new_name.unwrap_or_else(|| resolved.name.clone());
    manifest.artifact = format!("{}-{}.npk", manifest.name, manifest.version).into();
    manifest.sha256 = String::new();
    manifest.artifact_event = None;
    manifest.repo = None;
    manifest.commit = None;
    manifest.fork_of = Some(ForkOf {
        publisher: resolved.publisher.clone(),
        name: resolved.name.clone(),
        release: resolved.release_event_id.clone(),
    });
    validate_manifest_metadata(&manifest, false)?;
    fs::create_dir_all(output.join(".npack"))?;
    fs::write(&embedded, serde_json::to_vec_pretty(&manifest)?)?;
    println!(
        "wrote fork manifest {} -- edit the files, bump the version if needed, then run:\n  npack pack {} --output {}",
        embedded.display(),
        output.display(),
        manifest.artifact.display()
    );
    Ok(())
}

fn inspect_artifact(path: &Path) -> Result<()> {
    if path.extension().and_then(|ext| ext.to_str()) == Some("npk") {
        let manifest = load_embedded_manifest(path)?;
        print!("{}", inspect_npk(&manifest));
        return Ok(());
    }
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    match Object::parse(&bytes).context("parsing executable")? {
        Object::Elf(elf) => {
            println!("format: elf");
            if let Some(interpreter) = elf.interpreter {
                println!("interpreter: {interpreter}");
            }
            if elf.libraries.is_empty() {
                println!("needed: none");
            } else {
                for library in elf.libraries {
                    println!("needed: {library}");
                }
            }
        }
        Object::PE(_) => println!("format: pe"),
        Object::Mach(_) => println!("format: mach-o"),
        Object::Archive(_) => println!("format: archive"),
        Object::Unknown(magic) => println!("format: unknown ({magic:?})"),
        _ => println!("format: unknown"),
    }
    Ok(())
}

/// Renders the `npack inspect` report for an .npk's embedded manifest.
fn inspect_npk(manifest: &Manifest) -> String {
    let mut lines = vec![
        "format: npk".to_string(),
        format!("publisher: {}", display_publisher(&manifest.publisher)),
        format!("name: {}", manifest.name),
        format!("version: {}", manifest.version),
        format!("os: {}", manifest.os),
        format!("arch: {}", manifest.arch),
        format!("sha256: {}", manifest.sha256),
    ];
    if let Some(icon) = &manifest.app.icon {
        lines.push(format!("icon: {}", icon.display()));
    }
    if manifest.dependencies.is_empty() {
        lines.push("dependencies: none".to_string());
    } else {
        for dependency in &manifest.dependencies {
            let publisher = dependency
                .publisher
                .as_deref()
                .map(display_publisher)
                .map(|publisher| format!("{publisher}/"))
                .unwrap_or_default();
            lines.push(format!(
                "dependency: {}{} {}",
                publisher, dependency.name, dependency.requirement
            ));
        }
    }
    lines.join("\n") + "\n"
}

fn write_manifest(artifact: &Path, output: &Path) -> Result<()> {
    if artifact.extension().and_then(|ext| ext.to_str()) != Some("npk") {
        bail!("manifest generation requires an .npk artifact");
    }
    let manifest = load_embedded_manifest(artifact)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, serde_json::to_vec_pretty(&manifest)?)
        .with_context(|| format!("writing manifest {}", output.display()))?;
    println!("wrote manifest {}", output.display());
    Ok(())
}

fn appstream_command(artifact: &Path, output: Option<&Path>) -> Result<()> {
    if artifact.extension().and_then(|ext| ext.to_str()) != Some("npk") {
        bail!("appstream generation requires an .npk artifact");
    }
    let manifest = load_embedded_manifest(artifact)?;
    if manifest.app.desktop_file.is_some() && manifest.app.icon.is_none() {
        eprintln!(
            "warning: package declares app.desktop_file but no app.icon; \
             the AppStream document will have no <icon> element"
        );
    }
    let xml = appstream_xml(&manifest);
    match output {
        Some(output) => {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(output, &xml)
                .with_context(|| format!("writing appstream metadata {}", output.display()))?;
            println!("wrote appstream metadata {}", output.display());
        }
        None => print!("{xml}"),
    }
    Ok(())
}

/// Renders an AppStream component document from a manifest's `app` metadata,
/// per the freedesktop.org AppStream specification:
/// <https://www.freedesktop.org/software/appstream/docs/chap-Metadata.html>.
fn appstream_xml(manifest: &Manifest) -> String {
    let app = &manifest.app;
    let component_type = if app.desktop_file.is_some() {
        "desktop-application"
    } else {
        "console-application"
    };
    // AppStream component IDs are conventionally reverse-DNS; npack has no
    // domain per publisher (publishers are Nostr pubkeys), so namespace every
    // generated ID under the npack project the way Flatpak namespaces IDs for
    // developers without a domain (e.g. io.github.<user>.<app>).
    let id = xml_escape(&format!(
        "io.npack.{}.{}",
        manifest.publisher, manifest.name
    ));
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!("<component type=\"{component_type}\">\n"));
    xml.push_str(&format!("  <id>{id}</id>\n"));
    xml.push_str(&format!("  <name>{}</name>\n", xml_escape(&manifest.name)));
    if let Some(summary) = &app.summary {
        xml.push_str(&format!("  <summary>{}</summary>\n", xml_escape(summary)));
    }
    if let Some(license) = &app.license {
        xml.push_str(&format!(
            "  <project_license>{}</project_license>\n",
            xml_escape(license)
        ));
    }
    xml.push_str("  <metadata_license>CC0-1.0</metadata_license>\n");
    if let Some(homepage) = &app.homepage {
        xml.push_str(&format!(
            "  <url type=\"homepage\">{}</url>\n",
            xml_escape(homepage)
        ));
    }
    if let Some(description) = &app.description {
        xml.push_str(&format!(
            "  <description>\n    <p>{}</p>\n  </description>\n",
            xml_escape(description)
        ));
    }
    if let Some(icon) = &app.icon {
        // Metainfo documents may only reference "stock" (an icon-theme name)
        // or "remote" (a URL) icons; "cached"/"local" are filled in later by
        // an AppStream catalogue generator, not hand-written here.
        let stock_name = icon
            .file_stem()
            .map(|stem| stem.to_string_lossy())
            .unwrap_or_default();
        xml.push_str(&format!(
            "  <icon type=\"stock\">{}</icon>\n",
            xml_escape(&stock_name)
        ));
    }
    if !app.categories.is_empty() {
        xml.push_str("  <categories>\n");
        for category in &app.categories {
            xml.push_str(&format!(
                "    <category>{}</category>\n",
                xml_escape(category)
            ));
        }
        xml.push_str("  </categories>\n");
    }
    if !app.screenshots.is_empty() {
        xml.push_str("  <screenshots>\n");
        for (index, screenshot) in app.screenshots.iter().enumerate() {
            let primary = if index == 0 { " type=\"default\"" } else { "" };
            xml.push_str(&format!(
                "    <screenshot{primary}>\n      <image>{}</image>\n    </screenshot>\n",
                xml_escape(screenshot)
            ));
        }
        xml.push_str("  </screenshots>\n");
    }
    if let Some(desktop_file) = &app.desktop_file {
        let desktop_id = desktop_file
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        xml.push_str(&format!(
            "  <launchable type=\"desktop-id\">{}</launchable>\n",
            xml_escape(&desktop_id)
        ));
    } else {
        // A console-application component must advertise the binary it
        // provides; npack's packing convention installs it as bin/<name>.
        xml.push_str(&format!(
            "  <provides>\n    <binary>{}</binary>\n  </provides>\n",
            xml_escape(&manifest.name)
        ));
    }
    if let Some(release_date) = &app.release_date {
        xml.push_str("  <releases>\n");
        xml.push_str(&format!(
            "    <release version=\"{}\" date=\"{}\"/>\n",
            xml_escape(&manifest.version),
            xml_escape(release_date)
        ));
        xml.push_str("  </releases>\n");
    }
    xml.push_str("</component>\n");
    xml
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn fetch_blob(sha256: &str, servers: &[String], output: &Path) -> Result<()> {
    let expected: Sha256Hash = sha256
        .parse()
        .context("sha256 must be 64 hexadecimal characters")?;
    if servers.is_empty() {
        bail!("no Blossom servers configured; pass --server or configure [storage].blossom");
    }
    let server_urls = servers
        .iter()
        .map(|server| Url::parse(server).map(DownloadTarget::BlossomOrigin))
        .collect::<Result<Vec<_>, _>>()?;
    let bar = download_progress_bar(format!("Fetching {sha256} ({} mirror(s))", servers.len()));
    let bytes = download_matching_blob(&server_urls, expected, &bar).await;
    bar.finish_and_clear();
    let bytes = bytes.context("no Blossom server returned the expected SHA-256")?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, &bytes).with_context(|| format!("writing {}", output.display()))?;
    println!("fetched {} bytes to {}", bytes.len(), output.display());
    Ok(())
}

/// Progress-bar style for a download whose total size is known upfront
/// (the server sent a `Content-Length` header).
fn download_bar_style_determinate() -> ProgressStyle {
    ProgressStyle::with_template("{msg} {bar:28.cyan/blue} {bytes}/{total_bytes} ({bytes_per_sec})")
        .expect("static template is valid")
        .progress_chars("=> ")
}

/// Progress-bar style for a download with no known total: an animated
/// spinner plus a running byte count instead of a filled bar.
fn download_bar_style_indeterminate() -> ProgressStyle {
    ProgressStyle::with_template("{spinner:.cyan} {msg} {bytes} ({bytes_per_sec})")
        .expect("static template is valid")
}

/// Downloads `sha256`'s blob from `server_url`'s Blossom endpoint, driving
/// `bar`'s byte count as the response streams in and switching to a
/// determinate bar once/if the server's `Content-Length` is known.
///
/// Bypasses `BlossomClient::get_blob`, which buffers the entire response
/// internally with no progress hook; every call site here passes no Blossom
/// signer, so this only needs to replicate the plain unauthenticated GET
/// (`BlossomClient`'s own redirect handling is just `reqwest`'s default
/// `Policy::limited(10)`, which `reqwest` already follows transparently).
async fn download_blob_with_progress(
    target: &DownloadTarget,
    sha256: Sha256Hash,
    bar: &ProgressBar,
) -> Result<Vec<u8>> {
    let url = match target {
        DownloadTarget::Direct(url) => url.clone(),
        DownloadTarget::BlossomOrigin(origin) => origin
            .join(&sha256.to_string())
            .context("building blob URL")?,
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .context("building HTTP client")?;
    let response = client
        .get(url)
        .send()
        .await
        .context("requesting artifact")?
        .error_for_status()
        .context("artifact server returned an error status")?;
    bar.set_position(0);
    if let Some(total) = response.content_length() {
        bar.set_length(total);
        bar.set_style(download_bar_style_determinate());
    } else {
        bar.set_style(download_bar_style_indeterminate());
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading artifact download stream")?;
        bytes.extend_from_slice(&chunk);
        bar.inc(chunk.len() as u64);
    }
    Ok(bytes)
}

/// Tries each candidate URL in order until one streams back bytes matching
/// `expected`, animating `bar` for whichever attempt is currently in
/// flight. Mirrors that error or return the wrong hash are skipped, same as
/// the previous `BlossomClient::get_blob`-based retry loop.
async fn download_matching_blob(
    candidates: &[DownloadTarget],
    expected: Sha256Hash,
    bar: &ProgressBar,
) -> Option<Vec<u8>> {
    for target in candidates {
        let candidate = match download_blob_with_progress(target, expected, bar).await {
            Ok(candidate) => candidate,
            Err(_) => continue,
        };
        if Sha256Hash::hash(&candidate) == expected {
            return Some(candidate);
        }
    }
    None
}

/// A byte-progress bar for a Blossom download: an animated bar on a
/// terminal, or a no-op hidden bar when stderr is piped (matching the
/// plain-text fallback used everywhere else in this file).
fn download_progress_bar(message: String) -> ProgressBar {
    if std::io::stderr().is_terminal() {
        let bar = ProgressBar::new(0);
        bar.set_draw_target(ProgressDrawTarget::stderr());
        bar.set_style(download_bar_style_indeterminate());
        bar.set_message(message);
        bar.enable_steady_tick(Duration::from_millis(80));
        bar
    } else {
        ProgressBar::hidden()
    }
}

/// Prints what the path checks found, in words a publisher can act on.
fn print_path_findings(findings: &[pathcheck::Finding]) {
    if findings.is_empty() {
        return;
    }
    eprintln!(
        "warning: {} path problem(s) found. The same package is installed under \
         ~/.local for one person and under / for everyone, so a fixed path may work in only \
         one mode:",
        findings.len()
    );
    for finding in findings.iter().take(pathcheck::MAX_SHOWN) {
        eprintln!("{}", finding.render());
    }
    if findings.len() > pathcheck::MAX_SHOWN {
        eprintln!("  ...and {} more", findings.len() - pathcheck::MAX_SHOWN);
    }
    eprintln!(
        "  Fix them, or list a path as intentional with --allow-path or in {}.",
        pathcheck::ALLOW_FILE
    );
}

/// `npack pack`: checks the source for hard-coded install paths (warnings, or
/// an error with `--strict`), then builds the archive.
fn pack_with_path_checks(
    source: &Path,
    output: &Path,
    strict: bool,
    extra_allow: &[String],
) -> Result<()> {
    if let Some(bad) = extra_allow.iter().find(|path| !path.starts_with('/')) {
        bail!("--allow-path must be an absolute path, got {bad}");
    }
    if source.is_dir() {
        let entries = pathcheck::load_dir(source)?;
        templates::validate_entries(&entries)?;
        let mut allow = pathcheck::allow_from_entries(&entries);
        allow.extend(extra_allow.iter().cloned());
        let root = fs::canonicalize(source)
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        let findings = pathcheck::check(
            &entries,
            &pathcheck::Options {
                source_root: root.as_deref(),
                allow: &allow,
            },
        );
        print_path_findings(&findings);
        if strict && !findings.is_empty() {
            bail!(
                "{} hard-coded path(s) found and --strict is set; nothing was written",
                findings.len()
            );
        }
    }
    pack_npk(source, output)
}

fn pack_npk(source: &Path, output: &Path) -> Result<()> {
    if !source.is_dir() {
        bail!("package source must be a directory");
    }
    let embedded_manifest = source.join(".npack/manifest.json");
    if embedded_manifest.exists() {
        let bytes = fs::read(&embedded_manifest)
            .with_context(|| format!("reading {}", embedded_manifest.display()))?;
        let manifest: Manifest =
            serde_json::from_slice(&bytes).context("parsing embedded .npack/manifest.json")?;
        validate_manifest_metadata(&manifest, false)?;
        if let Some(icon) = &manifest.app.icon
            && !source.join(icon).is_file()
        {
            bail!(
                "manifest app.icon {} not found in package source",
                icon.display()
            );
        }
        if let Some(desktop_file) = &manifest.app.desktop_file {
            let desktop_path = source.join(desktop_file);
            let contents = fs::read_to_string(&desktop_path).with_context(|| {
                format!(
                    "reading manifest app.desktop_file {}",
                    desktop_path.display()
                )
            })?;
            validate_desktop_file(&contents)?;
        }
    }
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(output)?;
    let encoder = zstd::Encoder::new(file, 3)?;
    let mut archive = tar::Builder::new(encoder);
    let mut entries = Vec::new();
    collect_package_entries(source, &mut entries)?;
    entries.sort();
    let entry_count = entries.len();
    for path in entries {
        let relative = path.strip_prefix(source)?;
        let metadata = fs::symlink_metadata(&path)?;
        // Do NOT call Header::set_path here: it writes only the 100-byte
        // name field and hard-fails on longer paths (deep node_modules
        // trees). append_data -> prepare_header_path sets the path itself,
        // emitting a GNU long-name extension entry when it does not fit.
        let mut header = tar::Header::new_gnu();
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mode(if metadata.file_type().is_dir() {
            0o755
        } else {
            metadata.permissions().mode() & 0o7777
        });
        if metadata.file_type().is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_link_name(fs::read_link(&path)?)?;
            header.set_size(0);
            header.set_cksum();
            archive.append_data(&mut header, relative, io::empty())?;
        } else if metadata.file_type().is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_cksum();
            archive.append_data(&mut header, relative, io::empty())?;
        } else {
            header.set_size(metadata.len());
            header.set_cksum();
            archive.append_data(&mut header, relative, fs::File::open(&path)?)?;
        }
    }
    let encoder = archive.into_inner()?;
    encoder.finish()?;
    println!("packed {} entries into {}", entry_count, output.display());
    Ok(())
}

fn collect_package_entries(current: &Path, entries: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(current)? {
        let path = entry?.path();
        let file_type = fs::symlink_metadata(&path)?.file_type();
        if file_type.is_dir() {
            entries.push(path.clone());
            collect_package_entries(&path, entries)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            entries.push(path);
        } else {
            bail!("unsupported package entry: {}", path.display());
        }
    }
    Ok(())
}

struct InstallRefOptions<'a> {
    relays: &'a [String],
    store: Option<&'a Path>,
    user: bool,
    trusted_publishers: &'a [String],
    user_pubkey: Option<&'a str>,
    lockfile: Option<&'a Path>,
    locked_packages: Option<&'a Lockfile>,
    blossom_servers: &'a [String],
    allowed_capabilities: &'a [String],
    /// Auto-grant post-install-script to trusted publishers.
    allow_post_install_from_trusted: bool,
    /// The platform this machine is; releases naming another are skipped.
    platform: Option<&'a str>,
    offline: bool,
    /// Cancellation is checked at the start of processing each package in
    /// the dependency graph; never mid-download or mid-install of a package
    /// already in progress, so it cannot leave the store half-installed.
    /// Progress is updated at the same checkpoints.
    control: Option<Arc<TransactionControl>>,
}

async fn install_ref(
    name: &str,
    publisher: Option<String>,
    options: InstallRefOptions<'_>,
    requirement: Option<String>,
) -> Result<()> {
    let InstallRefOptions {
        relays,
        store,
        user,
        trusted_publishers,
        user_pubkey,
        lockfile,
        locked_packages,
        blossom_servers,
        allowed_capabilities,
        allow_post_install_from_trusted,
        platform,
        offline,
        control,
    } = options;
    let client = Client::default();
    if !offline {
        if let Some(control) = &control {
            control.set_progress("connecting", None, None);
        }
        let spinner = Spinner::start(format!("Connecting to {} relay(s)...", relays.len()));
        let started = Instant::now();
        for relay in relays {
            client.add_relay(relay).await?;
        }
        connect_with_timeout(&client).await?;
        add_user_relays(&client, user_pubkey).await?;
        spinner.finish(&format!(" done in {:.1}s", started.elapsed().as_secs_f32()));
    }
    let (root, prefix) = install_paths(store, user);
    let mut state = ResolverState {
        client: &client,
        allowed_capabilities,
        allow_post_install_from_trusted,
        user,
        trusted_publishers,
        blossom_servers,
        root: &root,
        prefix: &prefix,
        locked_packages,
        visiting: Vec::new(),
        installed: Vec::new(),
        selected: HashMap::new(),
        platform,
        offline,
        control,
    };
    install_remote_package(&mut state, name.to_owned(), publisher, requirement).await?;
    if !offline {
        client.disconnect().await;
    }
    if let Some(lockfile) = locked_packages {
        verify_locked_order(lockfile, &state.installed)?;
        verify_locked_install(lockfile, &root)?;
    }
    if let Some(lockfile) = lockfile {
        write_lockfile(lockfile, &root, &state.installed)?;
    }
    let display_order = state
        .installed
        .iter()
        .map(|package| display_package_reference(package))
        .collect::<Vec<_>>();
    println!("install order: {}", display_order.join(" -> "));
    Ok(())
}

fn write_lockfile(path: &Path, root: &Path, install_order: &[String]) -> Result<()> {
    let installed = installed_packages(Some(root))?;
    let mut packages = Vec::new();
    for key in install_order {
        let package = installed
            .iter()
            .find(|package| {
                let package_key = format!("{}/{}", package.publisher, package.name);
                package_key == *key || package.name == *key
            })
            .with_context(|| format!("installed package missing from lockfile: {key}"))?;
        packages.push(LockedPackage {
            publisher: package.publisher.clone(),
            name: package.name.clone(),
            version: package.version.clone(),
            sha256: package.sha256.clone(),
            dependencies: package.dependencies.clone(),
            conflicts: package.conflicts.clone(),
            runtime_requires: package.runtime_requires.clone(),
            provides: package.provides.clone(),
        });
    }
    let lockfile = Lockfile {
        version: 1,
        packages,
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(&lockfile)?)?;
    Ok(())
}

fn load_lockfile(path: &Path) -> Result<Lockfile> {
    let bytes = fs::read(path).with_context(|| format!("reading lockfile {}", path.display()))?;
    let mut lockfile: Lockfile = serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing lockfile {}", path.display()))?;
    if lockfile.version != 1 {
        bail!("unsupported lockfile version: {}", lockfile.version);
    }
    let mut identities = HashSet::new();
    for package in &mut lockfile.packages {
        package.publisher = normalize_publisher_reference(&package.publisher);
        PublicKey::parse(&package.publisher)
            .with_context(|| format!("invalid lockfile publisher: {}", package.publisher))?;
        Version::parse(&package.version)
            .with_context(|| format!("invalid lockfile version: {}", package.version))?;
        validate_package_name(&package.name, "lockfile package name")?;
        if package.sha256.len() != 64 || !package.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!(
                "invalid lockfile SHA-256 for {}/{}",
                package.publisher,
                package.name
            );
        }
        if !identities.insert(format!("{}/{}", package.publisher, package.name)) {
            bail!(
                "duplicate package in lockfile: {}/{}",
                package.publisher,
                package.name
            );
        }
        for dependency in package
            .dependencies
            .iter_mut()
            .chain(package.conflicts.iter_mut())
        {
            if let Some(publisher) = &mut dependency.publisher {
                *publisher = normalize_publisher_reference(publisher);
                PublicKey::parse(publisher).with_context(|| {
                    format!("invalid lockfile dependency publisher: {publisher}")
                })?;
            }
            VersionReq::parse(&dependency.requirement)
                .with_context(|| format!("invalid lockfile requirement for {}", dependency.name))?;
        }
        validate_dependency_declarations(&package.dependencies)?;
        validate_dependency_declarations(&package.conflicts)?;
        validate_capability_declarations(&package.runtime_requires, "runtime requirement")?;
        validate_capability_declarations(&package.provides, "provided capability")?;
    }
    validate_lockfile_graph(&lockfile)?;
    Ok(lockfile)
}

fn validate_lockfile_graph(lockfile: &Lockfile) -> Result<()> {
    for package in &lockfile.packages {
        for dependency in &package.dependencies {
            let matches = lockfile.packages.iter().filter(|candidate| {
                candidate.name == dependency.name
                    && dependency
                        .publisher
                        .as_deref()
                        .is_none_or(|publisher| candidate.publisher == publisher)
            });
            let candidates = matches.collect::<Vec<_>>();
            let candidate = match candidates.as_slice() {
                [candidate] => candidate,
                [] => bail!(
                    "lockfile dependency is missing: {}/{} depends on {}",
                    package.publisher,
                    package.name,
                    dependency.name
                ),
                _ => bail!(
                    "lockfile dependency is ambiguous: {}/{} depends on {}",
                    package.publisher,
                    package.name,
                    dependency.name
                ),
            };
            let requirement = VersionReq::parse(&dependency.requirement)?;
            let version = Version::parse(&candidate.version)?;
            if !requirement.matches(&version) {
                bail!(
                    "lockfile dependency does not satisfy requirement: {}/{} requires {} {}, locked {}",
                    package.publisher,
                    package.name,
                    dependency.name,
                    dependency.requirement,
                    candidate.version
                );
            }
        }
        for conflict in &package.conflicts {
            let matches = lockfile.packages.iter().any(|candidate| {
                candidate.name == conflict.name
                    && conflict
                        .publisher
                        .as_deref()
                        .is_none_or(|publisher| candidate.publisher == publisher)
                    && VersionReq::parse(&conflict.requirement)
                        .ok()
                        .and_then(|requirement| {
                            Version::parse(&candidate.version)
                                .ok()
                                .map(|version| requirement.matches(&version))
                        })
                        .unwrap_or(false)
            });
            if matches {
                bail!(
                    "lockfile conflict is present: {}/{} conflicts with {}",
                    package.publisher,
                    package.name,
                    conflict.name
                );
            }
        }
    }
    Ok(())
}

fn verify_locked_order(lockfile: &Lockfile, installed: &[String]) -> Result<()> {
    let expected = lockfile
        .packages
        .iter()
        .map(|package| format!("{}/{}", package.publisher, package.name))
        .collect::<Vec<_>>();
    if expected != installed {
        bail!(
            "locked install order differs: expected {}, got {}",
            expected.join(" -> "),
            installed.join(" -> ")
        );
    }
    Ok(())
}

fn verify_locked_install(lockfile: &Lockfile, root: &Path) -> Result<()> {
    let installed = installed_packages(Some(root))?;
    if installed.len() != lockfile.packages.len() {
        bail!(
            "locked install contains {} packages, expected {}",
            installed.len(),
            lockfile.packages.len()
        );
    }
    for locked in &lockfile.packages {
        let found = installed.iter().any(|package| {
            package.publisher == locked.publisher
                && package.name == locked.name
                && package.version == locked.version
                && package.sha256 == locked.sha256
                && package.dependencies == locked.dependencies
                && package.conflicts == locked.conflicts
                && package.runtime_requires == locked.runtime_requires
                && package.provides == locked.provides
        });
        if !found {
            bail!(
                "locked package was not installed: {}/{} {}",
                locked.publisher,
                locked.name,
                locked.version
            );
        }
    }
    Ok(())
}

use std::future::Future;
use std::pin::Pin;

struct ResolverState<'a> {
    client: &'a Client,
    allowed_capabilities: &'a [String],
    allow_post_install_from_trusted: bool,
    user: bool,
    trusted_publishers: &'a [String],
    blossom_servers: &'a [String],
    root: &'a Path,
    prefix: &'a Path,
    locked_packages: Option<&'a Lockfile>,
    visiting: Vec<String>,
    installed: Vec<String>,
    selected: HashMap<String, Manifest>,
    platform: Option<&'a str>,
    offline: bool,
    control: Option<Arc<TransactionControl>>,
}

fn cached_release_path(root: &Path, package: &LockedPackage) -> PathBuf {
    root.join("metadata")
        .join("releases")
        .join(&package.publisher)
        .join(&package.name)
        .join(format!("{}-{}.json", package.version, package.sha256))
}

fn cache_release(root: &Path, event: &Event) -> Result<()> {
    let name = tag_value(event, "name").context("release has no name")?;
    validate_package_name(name, "release package name")?;
    let version = tag_value(event, "version").context("release has no version")?;
    let sha256 = tag_value(event, "x").context("release has no artifact hash")?;
    let directory = root
        .join("metadata")
        .join("releases")
        .join(event.pubkey.to_hex())
        .join(name);
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join(format!("{version}-{sha256}.json")),
        serde_json::to_vec_pretty(event)?,
    )?;
    Ok(())
}

fn load_cached_release(root: &Path, package: &LockedPackage) -> Result<Event> {
    let path = cached_release_path(root, package);
    let event: Event = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("reading cached release {}", path.display()))?,
    )?;
    event
        .verify()
        .context("cached release has invalid signature")?;
    if !release_event_is_v1(&event)
        || event.pubkey.to_hex() != package.publisher
        || tag_value(&event, "name") != Some(package.name.as_str())
        || tag_value(&event, "version") != Some(package.version.as_str())
        || tag_value(&event, "x") != Some(package.sha256.as_str())
    {
        bail!("cached release does not match the lockfile");
    }
    Ok(event)
}

fn cached_artifact_path(root: &Path, event_id: &EventId) -> PathBuf {
    root.join("metadata")
        .join("artifacts")
        .join(format!("{}.json", event_id.to_hex()))
}

fn cache_artifact(root: &Path, event: &Event) -> Result<()> {
    let path = cached_artifact_path(root, &event.id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(event)?)?;
    Ok(())
}

fn load_cached_artifact(root: &Path, event_id: EventId) -> Result<Event> {
    let path = cached_artifact_path(root, &event_id);
    let event: Event = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("reading cached artifact {}", path.display()))?,
    )?;
    event
        .verify()
        .context("cached artifact has invalid signature")?;
    if event.kind.as_u16() != 1063 {
        bail!("cached artifact is not a NIP-94 event");
    }
    Ok(event)
}

/// Events per relay request and the most pages read for one query. Relays cap
/// how many events one request returns, so a single query only ever sees the
/// newest slice of everything published.
const EVENT_PAGE_SIZE: usize = 500;
const EVENT_MAX_PAGES: usize = 40;

/// Every event matching `filter`, reading older and older pages until a relay
/// has nothing more to give (or `EVENT_MAX_PAGES`). Without this a busy relay
/// hides older releases behind the newest few hundred events of all publishers.
async fn fetch_events_paged(client: &Client, filter: Filter) -> Result<Vec<Event>> {
    let mut seen = HashSet::<EventId>::new();
    let mut events = Vec::new();
    let mut until: Option<Timestamp> = None;
    for _ in 0..EVENT_MAX_PAGES {
        let mut page_filter = filter.clone().limit(EVENT_PAGE_SIZE);
        if let Some(until) = until {
            page_filter = page_filter.until(until);
        }
        let page = client
            .fetch_events(page_filter)
            .timeout(std::time::Duration::from_secs(10))
            .await?;
        let page_len = page.len();
        let oldest = page.iter().map(|event| event.created_at).min();
        let before = events.len();
        for event in page {
            if seen.insert(event.id) {
                events.push(event);
            }
        }
        // A short page means the relays are out of older events; a page with
        // nothing new means they keep repeating the same ones.
        if page_len < EVENT_PAGE_SIZE || events.len() == before {
            break;
        }
        match oldest {
            Some(oldest) => until = Some(oldest),
            None => break,
        }
    }
    Ok(events)
}

async fn fetch_revoked_release_ids(client: &Client) -> Result<Vec<(String, String)>> {
    Ok(
        fetch_events_paged(client, Filter::new().kind(Kind::Custom(REVOCATION_KIND)))
            .await?
            .into_iter()
            .filter(|event| event.verify().is_ok())
            .filter(revocation_event_is_v1)
            .filter_map(|event| {
                tag_value(&event, "e").map(|release| (event.pubkey.to_hex(), release.to_owned()))
            })
            .collect(),
    )
}

/// Queries relays for the highest-version, verified, non-revoked release
/// event matching `name` and the supplied trust/lockfile/semver constraints.
#[allow(clippy::too_many_arguments)]
async fn fetch_verified_release(
    client: &Client,
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    locked_package: Option<&LockedPackage>,
    target_os: &str,
    target_arch: &str,
    target_platform: Option<&str>,
) -> Result<Event> {
    // Ask the relay only for the wanted publisher's releases when known: an
    // unfiltered query returns just the newest 500 events of everything, so on
    // a busy relay a newer release of this package can fall outside the window
    // and be missed (update checks then report "up to date").
    let mut filter = Filter::new().kind(Kind::Custom(RELEASE_KIND));
    if let Some(author) = publisher.and_then(|publisher| PublicKey::parse(publisher).ok()) {
        filter = filter.author(author);
    }
    let releases = fetch_events_paged(client, filter).await?;
    let revoked = fetch_revoked_release_ids(client).await?;
    select_release(
        releases,
        &revoked,
        name,
        publisher,
        requirement,
        trusted_publishers,
        locked_package,
        target_os,
        target_arch,
        target_platform,
    )
    .with_context(|| format!("no verified release found for {name}"))
}

/// Picks the highest-version, verified, non-revoked release among `releases`
/// that matches the name and the trust/lockfile/semver/os-arch constraints.
/// Pure: shared by live discovery and the catalogue-first lookup.
#[allow(clippy::too_many_arguments)]
fn select_release(
    releases: Vec<Event>,
    revoked: &[(String, String)],
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    locked_package: Option<&LockedPackage>,
    target_os: &str,
    target_arch: &str,
    target_platform: Option<&str>,
) -> Option<Event> {
    // Cheap string checks first and the signature last: every filter is a pure
    // predicate, so the order does not change the result, but verifying every
    // event of a large catalogue before looking at its name made each call
    // take as long as the catalogue is big.
    releases
        .into_iter()
        .filter(|event| tag_value(event, "name") == Some(name))
        .filter(|event| release_matches_target(event, target_os, target_arch))
        .filter(|event| release_matches_platform(event, target_platform))
        .filter(|event| publisher.is_none_or(|publisher| event.pubkey.to_hex() == publisher))
        .filter(|event| {
            trusted_publishers.is_empty()
                || trusted_publishers
                    .iter()
                    .any(|trusted| trusted == &event.pubkey.to_hex())
        })
        .filter(|event| {
            locked_package.is_none_or(|package| {
                event.pubkey.to_hex() == package.publisher
                    && tag_value(event, "version") == Some(package.version.as_str())
                    && tag_value(event, "x") == Some(package.sha256.as_str())
            })
        })
        .filter(|event| {
            requirement.is_none_or(|req| {
                VersionReq::parse(req)
                    .ok()
                    .zip(tag_value(event, "version").and_then(|v| Version::parse(v).ok()))
                    .map(|(req, version)| req.matches(&version))
                    .unwrap_or(false)
            })
        })
        .filter(|event| {
            !revoked.iter().any(|(publisher, release_id)| {
                publisher == &event.pubkey.to_hex() && release_id == &event.id.to_hex()
            })
        })
        .filter(|event| release_event_is_v1(event) && event.verify().is_ok())
        .max_by_key(|event| {
            (
                tag_value(event, "version")
                    .and_then(|v| Version::parse(v).ok())
                    .unwrap_or_else(|| Version::new(0, 0, 0)),
                event.created_at.as_secs(),
                event.id.to_hex(),
            )
        })
}

/// Fetches and verifies the NIP-94 artifact event referenced by `release`.
async fn fetch_verified_artifact_event(client: &Client, release: &Event) -> Result<Event> {
    let artifact_event_id = tag_value(release, "artifact")
        .context("release has no artifact event")?
        .parse::<EventId>()?;
    let artifact_events = client
        .fetch_events(Filter::new().kind(Kind::Custom(1063)).id(artifact_event_id))
        .timeout(std::time::Duration::from_secs(10))
        .await?;
    artifact_events
        .into_iter()
        .find(|event| event.verify().is_ok())
        .context("no verified NIP-94 artifact event found")
}

/// Cross-checks a release and its artifact event and builds the resulting
/// `Manifest`. Performs no network access.
fn resolved_manifest(release: &Event, artifact_event: &Event) -> Result<(String, Manifest)> {
    if artifact_event.pubkey != release.pubkey {
        bail!("release and artifact event publishers do not match");
    }
    let sha256 = tag_value(release, "x")
        .context("release has no artifact hash")?
        .to_owned();
    validate_artifact_event(artifact_event, &release.pubkey, &sha256)?;
    let manifest = manifest_from_release(release, Path::new("artifact"), &sha256)?;
    Ok((sha256, manifest))
}

/// Collects candidate download URLs for an artifact: NIP-94 `url` tags,
/// the publisher's declared Blossom servers (NIP-96/BUD-03 kind 10063), and
/// any caller-supplied mirrors.
async fn collect_artifact_urls(
    client: &Client,
    publisher: &PublicKey,
    artifact_event: &Event,
    extra_servers: &[String],
) -> Vec<String> {
    let publisher_blossom_servers = discover_blossom_servers(client, publisher)
        .await
        .unwrap_or_default();
    let mut urls = artifact_event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "url")
        .filter_map(Tag::content)
        .map(str::to_owned)
        .collect::<Vec<String>>();
    urls.extend(publisher_blossom_servers);
    urls.extend(extra_servers.iter().cloned());
    urls.sort();
    urls.dedup();
    urls
}

/// Resolves and verifies a package's release metadata (relay discovery,
/// trust/semver/os-arch filtering, revocation check, NIP-94 artifact-event
/// verification) without downloading the artifact or installing anything.
#[allow(clippy::too_many_arguments)]
async fn resolve_release(
    client: &Client,
    root: &Path,
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    locked_package: Option<&LockedPackage>,
    target_os: &str,
    target_arch: &str,
    target_platform: Option<&str>,
) -> Result<ResolvedRelease> {
    match fetch_verified_release(
        client,
        name,
        publisher,
        requirement,
        trusted_publishers,
        locked_package,
        target_os,
        target_arch,
        target_platform,
    )
    .await
    {
        Ok(release) => finish_resolved_release(client, root, release, trusted_publishers).await,
        Err(native_err) => {
            if locked_package.is_some() {
                return Err(native_err);
            }
            match fetch_verified_nip82_asset(
                client,
                name,
                publisher,
                requirement,
                trusted_publishers,
                target_os,
                target_arch,
            )
            .await
            {
                Ok(asset) => Ok(nip82_resolved_release(&asset, trusted_publishers)),
                Err(_) => {
                    match fetch_verified_nsite(client, name, publisher, trusted_publishers).await {
                        Ok(site) => Ok(nsite_resolved_release(&site, trusted_publishers)),
                        Err(_) => Err(native_err),
                    }
                }
            }
        }
    }
}

/// Resolves exactly the release event `release_id`, applying the same
/// verification, trust, revocation, name, and os/arch checks as discovery by
/// name. Fails rather than falling back to another release.
#[allow(clippy::too_many_arguments)]
async fn resolve_pinned_release(
    client: &Client,
    root: &Path,
    release_id: EventId,
    name: &str,
    publisher: Option<&str>,
    trusted_publishers: &[String],
    target_os: &str,
    target_arch: &str,
) -> Result<ResolvedRelease> {
    let events = client
        .fetch_events(
            Filter::new()
                .kind(Kind::Custom(RELEASE_KIND))
                .id(release_id),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await?;
    let release = events
        .into_iter()
        .find(|event| event.id == release_id && event.verify().is_ok())
        .with_context(|| format!("no verified release event {}", release_id.to_hex()))?;
    if !release_event_is_v1(&release) {
        bail!(
            "release event {} is not a valid v1 release",
            release_id.to_hex()
        );
    }
    if tag_value(&release, "name") != Some(name) {
        bail!(
            "release event {} is not a release of {name}",
            release_id.to_hex()
        );
    }
    if let Some(publisher) = publisher
        && release.pubkey.to_hex() != publisher
    {
        bail!(
            "release event {} was not published by {publisher}",
            release_id.to_hex()
        );
    }
    if !trusted_publishers.is_empty()
        && !trusted_publishers
            .iter()
            .any(|trusted| trusted == &release.pubkey.to_hex())
    {
        bail!(
            "release event {} is from an untrusted publisher",
            release_id.to_hex()
        );
    }
    if !release_matches_target(&release, target_os, target_arch) {
        bail!(
            "release event {} does not match {target_os}/{target_arch}",
            release_id.to_hex()
        );
    }
    if fetch_revoked_release_ids(client)
        .await?
        .iter()
        .any(|(publisher, id)| publisher == &release.pubkey.to_hex() && id == &release.id.to_hex())
    {
        bail!("release event {} has been revoked", release_id.to_hex());
    }
    finish_resolved_release(client, root, release, trusted_publishers).await
}

async fn finish_resolved_release(
    client: &Client,
    root: &Path,
    release: Event,
    trusted_publishers: &[String],
) -> Result<ResolvedRelease> {
    cache_release(root, &release)?;
    let artifact_event = fetch_verified_artifact_event(client, &release).await?;
    cache_artifact(root, &artifact_event)?;
    let artifact_urls = collect_artifact_urls(client, &release.pubkey, &artifact_event, &[]).await;
    build_resolved_release(&release, &artifact_event, artifact_urls, trusted_publishers)
}

/// Resolves `name` from what is already on disk: the local catalogue for the
/// release and its revocations, and the artifact event cached by an earlier
/// live resolve. Returns `None` (never an error) when anything is missing, so
/// the caller falls back to the relays. Artifact URLs are only the NIP-94 `url`
/// tags, since publisher Blossom servers need a relay query; a caller that
/// downloads must resolve live.
#[allow(clippy::too_many_arguments)]
fn resolve_release_locally(
    catalogue_root: &Path,
    root: &Path,
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    target_os: &str,
    target_arch: &str,
    target_platform: Option<&str>,
) -> Option<ResolvedRelease> {
    let catalogue = load_catalogue(catalogue_root).ok().flatten()?;
    let revoked = revocation_pairs(&catalogue.revocations);
    let release = match select_release(
        catalogue.releases,
        &revoked,
        name,
        publisher,
        requirement,
        trusted_publishers,
        None,
        target_os,
        target_arch,
        target_platform,
    ) {
        Some(release) => release,
        None => {
            if let Some(asset) = select_nip82_asset(
                &catalogue.nip82_events,
                name,
                publisher,
                requirement,
                trusted_publishers,
                target_os,
                target_arch,
            ) {
                return Some(nip82_resolved_release(&asset, trusted_publishers));
            }
            let site = select_nsite(&catalogue.nsite_events, name, publisher, trusted_publishers)?;
            return Some(nsite_resolved_release(&site, trusted_publishers));
        }
    };
    let artifact_id = tag_value(&release, "artifact")?.parse::<EventId>().ok()?;
    let artifact_event = load_cached_artifact(root, artifact_id).ok()?;
    let artifact_urls = artifact_event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "url")
        .filter_map(Tag::content)
        .map(str::to_owned)
        .collect();
    build_resolved_release(&release, &artifact_event, artifact_urls, trusted_publishers).ok()
}

fn build_resolved_release(
    release: &Event,
    artifact_event: &Event,
    artifact_urls: Vec<String>,
    trusted_publishers: &[String],
) -> Result<ResolvedRelease> {
    let (_, manifest) = resolved_manifest(release, artifact_event)?;
    let publisher_trusted = trusted_publishers.is_empty()
        || trusted_publishers
            .iter()
            .any(|trusted| trusted == &release.pubkey.to_hex());
    let app = Some(AppListing::from_app(&manifest.app)).filter(|listing| !listing.is_empty());
    Ok(ResolvedRelease {
        publisher: manifest.publisher,
        name: manifest.name,
        version: manifest.version,
        sha256: manifest.sha256,
        os: manifest.os,
        arch: manifest.arch,
        format: manifest.format,
        platforms: manifest.platforms,
        kind: manifest.kind,
        fork_of: manifest.fork_of,
        artifact_urls,
        dependencies: manifest.dependencies,
        conflicts: manifest.conflicts,
        runtime_requires: manifest.runtime_requires,
        provides: manifest.provides,
        install_inputs: manifest.app.install_inputs,
        release_event_id: release.id.to_hex(),
        artifact_event_id: artifact_event.id.to_hex(),
        app,
        details: release_details(release),
        verification: VerificationResult {
            release_signature_valid: true,
            artifact_event_signature_valid: true,
            release_event_is_v1: true,
            publisher_trusted,
            revoked: false,
        },
    })
}

fn nip82_app_metadata(asset: &nip82::Nip82ResolvedAsset) -> AppMetadata {
    AppMetadata {
        summary: asset.summary.clone(),
        description: asset.description.clone(),
        homepage: asset.homepage.clone(),
        license: asset.license.clone(),
        categories: asset.categories.clone(),
        icon: None,
        screenshots: asset.screenshots.clone(),
        desktop_file: None,
        icon_blob: None,
        release_notes: asset.release_notes.clone(),
        support_url: None,
        download_size: asset.size,
        installed_size: None,
        release_date: None,
        install_inputs: Vec::new(),
    }
}

fn nip82_manifest(asset: &nip82::Nip82ResolvedAsset) -> Manifest {
    let ext = if asset.format == "flatpak" {
        "flatpak"
    } else {
        "AppImage"
    };
    Manifest {
        publisher: asset.publisher.clone(),
        name: asset.identifier.clone(),
        version: asset.version.clone(),
        artifact: PathBuf::from(format!("{}.{}", asset.identifier, ext)),
        sha256: asset.sha256.clone(),
        dependencies: Vec::new(),
        conflicts: Vec::new(),
        artifact_event: Some(asset.asset_event.id.to_hex()),
        repo: asset.repository.clone(),
        commit: None,
        os: asset.os.clone(),
        arch: asset.arch.clone(),
        format: asset.format.clone(),
        platforms: nip82::os_arch_to_platform(&asset.os, &asset.arch)
            .into_iter()
            .collect(),
        kind: None,
        fork_of: None,
        runtime_requires: Vec::new(),
        provides: Vec::new(),
        post_install: Vec::new(),
        app: nip82_app_metadata(asset),
    }
}

fn nip82_resolved_release(
    asset: &nip82::Nip82ResolvedAsset,
    trusted_publishers: &[String],
) -> ResolvedRelease {
    let manifest = nip82_manifest(asset);
    let publisher_trusted = trusted_publishers.is_empty()
        || trusted_publishers
            .iter()
            .any(|trusted| trusted == &asset.publisher);
    let app = Some(AppListing::from_app(&manifest.app)).filter(|listing| !listing.is_empty());
    ResolvedRelease {
        publisher: manifest.publisher,
        name: manifest.name,
        version: manifest.version,
        sha256: manifest.sha256,
        os: manifest.os,
        arch: manifest.arch,
        format: manifest.format,
        platforms: manifest.platforms,
        kind: manifest.kind,
        fork_of: manifest.fork_of,
        artifact_urls: asset.urls.clone(),
        dependencies: manifest.dependencies,
        conflicts: manifest.conflicts,
        runtime_requires: manifest.runtime_requires,
        provides: manifest.provides,
        install_inputs: manifest.app.install_inputs,
        release_event_id: asset.release_event.id.to_hex(),
        artifact_event_id: asset.asset_event.id.to_hex(),
        app,
        details: asset.repository.as_ref().map(|repo| ReleaseDetails {
            repo: Some(repo.clone()),
            ..ReleaseDetails::default()
        }),
        verification: VerificationResult {
            release_signature_valid: true,
            artifact_event_signature_valid: true,
            release_event_is_v1: true,
            publisher_trusted,
            revoked: false,
        },
    }
}

fn nip82_search_result(asset: &nip82::Nip82ResolvedAsset) -> SearchResult {
    let app_meta = nip82_app_metadata(asset);
    SearchResult {
        release_event_id: asset.release_event.id.to_hex(),
        publisher: asset.publisher.clone(),
        name: asset.identifier.clone(),
        version: asset.version.clone(),
        sha256: asset.sha256.clone(),
        content: asset.release_notes.clone().unwrap_or_default(),
        platforms: nip82::os_arch_to_platform(&asset.os, &asset.arch)
            .into_iter()
            .collect(),
        kind: None,
        fork_of: None,
        app: Some(AppListing::from_app(&app_meta)).filter(|listing| !listing.is_empty()),
        published_at: asset.release_event.created_at.as_secs(),
        compatible: true,
        details: asset.repository.as_ref().map(|repo| ReleaseDetails {
            repo: Some(repo.clone()),
            ..ReleaseDetails::default()
        }),
        provides: Vec::new(),
    }
}

fn select_nip82_asset(
    events: &[Event],
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    target_os: &str,
    target_arch: &str,
) -> Option<nip82::Nip82ResolvedAsset> {
    let req = requirement.and_then(|r| VersionReq::parse(r).ok());
    let has_flatpak = find_in_path("flatpak", &std::env::var("PATH").unwrap_or_default()).is_some();
    let mut candidates: Vec<nip82::Nip82ResolvedAsset> =
        nip82::resolve_nip82_events(events, target_os, target_arch, trusted_publishers)
            .into_iter()
            .filter(|asset| asset.identifier == name)
            .filter(|asset| publisher.is_none_or(|p| p == asset.publisher))
            .filter(|asset| {
                req.as_ref().is_none_or(|req| {
                    Version::parse(&asset.version)
                        .map(|v| req.matches(&v))
                        .unwrap_or(false)
                })
            })
            .collect();
    candidates.sort_by(|a, b| {
        let va = Version::parse(&a.version).ok();
        let vb = Version::parse(&b.version).ok();
        vb.cmp(&va).then_with(|| {
            let pa = if has_flatpak && a.format == "flatpak" {
                0
            } else if a.format == "appimage" {
                1
            } else {
                2
            };
            let pb = if has_flatpak && b.format == "flatpak" {
                0
            } else if b.format == "appimage" {
                1
            } else {
                2
            };
            pa.cmp(&pb)
        })
    });
    candidates.into_iter().next()
}

#[allow(clippy::too_many_arguments)]
async fn fetch_verified_nip82_asset(
    client: &Client,
    name: &str,
    publisher: Option<&str>,
    requirement: Option<&str>,
    trusted_publishers: &[String],
    target_os: &str,
    target_arch: &str,
) -> Result<nip82::Nip82ResolvedAsset> {
    let author = publisher.and_then(|p| PublicKey::parse(p).ok());
    let mut events = Vec::new();
    for kind in [
        nip82::APP_KIND,
        nip82::RELEASE_KIND,
        nip82::ASSET_KIND,
        nip82::DELETION_KIND,
    ] {
        let mut filter = Filter::new().kind(Kind::Custom(kind));
        if let Some(pk) = author {
            filter = filter.author(pk);
        }
        if kind == nip82::APP_KIND {
            filter = filter.identifier(name);
        }
        if let Ok(found) = fetch_events_paged(client, filter).await {
            events.extend(found);
        }
    }
    select_nip82_asset(
        &events,
        name,
        publisher,
        requirement,
        trusted_publishers,
        target_os,
        target_arch,
    )
    .with_context(|| format!("no verified NIP-82 release found for {name}"))
}

fn nsite_manifest(site: &nsite::NsiteResolvedSite) -> Manifest {
    let pkg_name = site.dtag.clone().unwrap_or_else(|| site.host.clone());
    Manifest {
        publisher: site.publisher.clone(),
        name: pkg_name,
        version: format!("0.0.{}", site.created_at),
        artifact: PathBuf::from(format!("{}.nsite.json", site.host)),
        sha256: site.manifest_sha256.clone(),
        dependencies: Vec::new(),
        conflicts: Vec::new(),
        artifact_event: None,
        repo: None,
        commit: None,
        os: "any".into(),
        arch: "any".into(),
        format: "nsite".into(),
        platforms: Vec::new(),
        kind: None,
        fork_of: None,
        runtime_requires: Vec::new(),
        provides: Vec::new(),
        post_install: Vec::new(),
        app: AppMetadata {
            summary: site.description.clone().or_else(|| site.title.clone()),
            description: site.description.clone(),
            homepage: Some(format!("nsite://{}/", site.host)),
            ..AppMetadata::default()
        },
    }
}

fn nsite_resolved_release(
    site: &nsite::NsiteResolvedSite,
    trusted_publishers: &[String],
) -> ResolvedRelease {
    let manifest = nsite_manifest(site);
    let publisher_trusted = trusted_publishers.is_empty()
        || trusted_publishers
            .iter()
            .any(|trusted| trusted == &site.publisher);
    let app = Some(AppListing::from_app(&manifest.app)).filter(|listing| !listing.is_empty());
    ResolvedRelease {
        publisher: manifest.publisher,
        name: manifest.name,
        version: manifest.version,
        sha256: manifest.sha256,
        os: manifest.os,
        arch: manifest.arch,
        format: manifest.format,
        platforms: manifest.platforms,
        kind: manifest.kind,
        fork_of: manifest.fork_of,
        artifact_urls: site.servers.clone(),
        dependencies: manifest.dependencies,
        conflicts: manifest.conflicts,
        runtime_requires: manifest.runtime_requires,
        provides: manifest.provides,
        install_inputs: manifest.app.install_inputs,
        release_event_id: site.event.id.to_hex(),
        artifact_event_id: site.event.id.to_hex(),
        app,
        details: None,
        verification: VerificationResult {
            release_signature_valid: true,
            artifact_event_signature_valid: true,
            release_event_is_v1: true,
            publisher_trusted,
            revoked: false,
        },
    }
}

fn nsite_search_result(site: &nsite::NsiteResolvedSite) -> SearchResult {
    let manifest = nsite_manifest(site);
    SearchResult {
        release_event_id: site.event.id.to_hex(),
        publisher: site.publisher.clone(),
        name: manifest.name,
        version: manifest.version,
        sha256: site.manifest_sha256.clone(),
        content: site.description.clone().unwrap_or_default(),
        platforms: Vec::new(),
        kind: Some("nsite".into()),
        fork_of: None,
        app: Some(AppListing::from_app(&manifest.app)).filter(|listing| !listing.is_empty()),
        published_at: site.created_at,
        compatible: true,
        details: None,
        provides: Vec::new(),
    }
}

fn select_nsite(
    events: &[Event],
    name: &str,
    publisher: Option<&str>,
    trusted_publishers: &[String],
) -> Option<nsite::NsiteResolvedSite> {
    nsite::resolve_nsite_events(events, trusted_publishers)
        .into_iter()
        .filter(|site| publisher.is_none_or(|p| p == site.publisher))
        .find(|site| site.dtag.as_deref() == Some(name) || site.host == name)
}

async fn fetch_verified_nsite(
    client: &Client,
    name: &str,
    publisher: Option<&str>,
    trusted_publishers: &[String],
) -> Result<nsite::NsiteResolvedSite> {
    let author = publisher.and_then(|p| PublicKey::parse(p).ok());
    let mut events = Vec::new();
    for kind in [nsite::NAMED_KIND, nsite::ROOT_KIND, nsite::DELETION_KIND] {
        let mut filter = Filter::new().kind(Kind::Custom(kind));
        if let Some(pk) = author {
            filter = filter.author(pk);
        }
        if kind == nsite::NAMED_KIND {
            filter = filter.identifier(name);
        }
        if let Ok(found) = fetch_events_paged(client, filter).await {
            events.extend(found);
        }
    }
    select_nsite(&events, name, publisher, trusted_publishers)
        .with_context(|| format!("no verified NIP-5A nsite found for {name}"))
}

struct ResolveClosureState<'a> {
    client: &'a Client,
    root: &'a Path,
    trusted_publishers: &'a [String],
    locked_packages: Option<&'a Lockfile>,
    target_os: &'a str,
    target_arch: &'a str,
    platform: Option<&'a str>,
    visiting: Vec<String>,
    resolved: Vec<ResolvedRelease>,
}

/// Resolves and verifies `name`'s release, then recurses into its declared
/// dependencies, accumulating the full closure in `state.resolved`.
/// Performs no downloads or installation.
fn resolve_dependency_closure<'a, 'b>(
    state: &'a mut ResolveClosureState<'b>,
    name: String,
    publisher: Option<String>,
    requirement: Option<String>,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let install_key = publisher
            .as_deref()
            .map_or_else(|| name.clone(), |publisher| format!("{publisher}/{name}"));
        if state
            .visiting
            .iter()
            .any(|visiting_name| visiting_name == &install_key)
        {
            bail!(
                "dependency cycle detected: {} -> {}",
                state.visiting.join(" -> "),
                name
            );
        }
        let existing = state.resolved.iter().find(|resolved| {
            resolved.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| resolved.publisher == publisher)
        });
        if let Some(existing) = existing {
            if let Some(requirement) = &requirement {
                let requirement = VersionReq::parse(requirement)?;
                let version = Version::parse(&existing.version)?;
                if !requirement.matches(&version) {
                    bail!(
                        "resolved package {}/{} does not satisfy requirement {requirement}",
                        existing.publisher,
                        existing.name
                    );
                }
            }
            return Ok(());
        }
        let locked_package = if let Some(lockfile) = state.locked_packages {
            let matches = lockfile
                .packages
                .iter()
                .filter(|package| {
                    package.name == name
                        && publisher
                            .as_deref()
                            .is_none_or(|publisher| package.publisher == publisher)
                })
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [package] => Some(*package),
                [] => None,
                _ => bail!("package {install_key} is ambiguous in the lockfile"),
            }
        } else {
            None
        };
        if state.locked_packages.is_some() && locked_package.is_none() {
            bail!("package {install_key} is not present in the lockfile");
        }
        state.visiting.push(install_key);
        let resolved = resolve_release(
            state.client,
            state.root,
            &name,
            publisher.as_deref(),
            requirement.as_deref(),
            state.trusted_publishers,
            locked_package,
            state.target_os,
            state.target_arch,
            state.platform,
        )
        .await?;
        let dependencies = resolved.dependencies.clone();
        state.resolved.push(resolved);
        for dependency in dependencies {
            resolve_dependency_closure(
                state,
                dependency.name,
                dependency.publisher,
                Some(dependency.requirement),
            )
            .await?;
        }
        state.visiting.pop();
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
async fn resolve_command(
    package: &str,
    requirement: Option<String>,
    relays: Vec<String>,
    os: Option<String>,
    arch: Option<String>,
    platform: Option<String>,
    trusted_publishers: Vec<String>,
    pubkey: Option<String>,
    lockfile: Option<PathBuf>,
    locked: bool,
    recursive: bool,
    release: Option<String>,
    config: &Config,
) -> Result<()> {
    let release = release
        .map(|id| {
            id.parse::<EventId>()
                .context("--release must be a 64-character hex event ID")
        })
        .transpose()?;
    let target_os = os.unwrap_or_else(|| OS.to_owned());
    let target_arch = arch.unwrap_or_else(|| ARCH.to_owned());
    let platform = platform.or_else(|| config.install.platform.clone());
    let relays = configured_relays(relays, config)?;
    let trusted_publishers = configured_publishers(trusted_publishers, config)?;
    let pubkey = pubkey.or_else(|| config.identity.pubkey.clone());
    let lockfile_data = lockfile.as_deref().map(load_lockfile).transpose()?;
    if locked && lockfile_data.is_none() {
        bail!("--locked requires --lockfile");
    }
    let (publisher, name) = package
        .split_once('/')
        .map_or((None, package), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });
    let client = Client::default();
    for relay in &relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    add_user_relays(&client, pubkey.as_deref()).await?;
    let root = default_store();
    fs::create_dir_all(&root)?;
    if recursive {
        let mut state = ResolveClosureState {
            client: &client,
            root: &root,
            trusted_publishers: &trusted_publishers,
            locked_packages: lockfile_data.as_ref(),
            target_os: &target_os,
            target_arch: &target_arch,
            platform: platform.as_deref(),
            visiting: Vec::new(),
            resolved: Vec::new(),
        };
        let result = resolve_dependency_closure(
            &mut state,
            name.to_owned(),
            publisher.clone(),
            requirement.clone(),
        )
        .await;
        client.disconnect().await;
        result?;
        println!("{}", serde_json::to_string_pretty(&state.resolved)?);
    } else {
        let locked_package = lockfile_data.as_ref().and_then(|lockfile| {
            lockfile.packages.iter().find(|candidate| {
                candidate.name == name
                    && publisher
                        .as_deref()
                        .is_none_or(|publisher| candidate.publisher == publisher)
            })
        });
        let result = if let Some(release_id) = release {
            resolve_pinned_release(
                &client,
                &root,
                release_id,
                name,
                publisher.as_deref(),
                &trusted_publishers,
                &target_os,
                &target_arch,
            )
            .await
        } else {
            resolve_release(
                &client,
                &root,
                name,
                publisher.as_deref(),
                requirement.as_deref(),
                &trusted_publishers,
                locked_package,
                &target_os,
                &target_arch,
                platform.as_deref(),
            )
            .await
        };
        client.disconnect().await;
        println!("{}", serde_json::to_string_pretty(&result?)?);
    }
    Ok(())
}

fn install_remote_package<'a, 'b>(
    state: &'a mut ResolverState<'b>,
    name: String,
    publisher: Option<String>,
    requirement: Option<String>,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        if state
            .control
            .as_deref()
            .is_some_and(TransactionControl::is_cancelled)
        {
            bail!("installation cancelled");
        }
        let install_key = publisher.as_deref().map_or_else(
            || name.to_owned(),
            |publisher| format!("{publisher}/{name}"),
        );
        if state
            .visiting
            .iter()
            .any(|visiting_name| visiting_name == &install_key)
        {
            bail!(
                "dependency cycle detected: {} -> {}",
                state.visiting.join(" -> "),
                name
            );
        }
        if state
            .installed
            .iter()
            .any(|installed_name| installed_name == &install_key)
        {
            return Ok(());
        }
        let selected = state.selected.iter().find(|(key, manifest)| {
            key.as_str() == install_key || (publisher.is_none() && manifest.name == name)
        });
        if let Some((key, manifest)) = selected {
            if let Some(requirement) = &requirement {
                let requirement = VersionReq::parse(requirement)?;
                let version = Version::parse(&manifest.version)?;
                if !requirement.matches(&version) {
                    bail!("selected package {key} does not satisfy requirement {requirement}");
                }
            }
            return Ok(());
        }
        if !state.trusted_publishers.is_empty()
            && publisher.as_deref().is_some_and(|publisher| {
                !state
                    .trusted_publishers
                    .iter()
                    .any(|trusted| trusted == publisher)
            })
        {
            bail!("publisher is not in the trusted publisher list");
        }
        let locked_package = if let Some(lockfile) = state.locked_packages {
            let matches = lockfile
                .packages
                .iter()
                .filter(|package| {
                    package.name == name
                        && publisher
                            .as_deref()
                            .is_none_or(|publisher| package.publisher == publisher)
                })
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [package] => Some(*package),
                [] => None,
                _ => bail!("package {install_key} is ambiguous in the lockfile"),
            }
        } else {
            None
        };
        if state.locked_packages.is_some() && locked_package.is_none() {
            bail!("package {install_key} is not present in the lockfile");
        }
        state.visiting.push(install_key.clone());
        let resolve_started = Instant::now();
        let resolving_spinner = if !state.offline {
            Some(Spinner::start(format!(
                "Resolving {}...",
                display_package_reference(&install_key)
            )))
        } else {
            None
        };
        if let Some(control) = &state.control {
            control.set_progress("resolving", Some(&install_key), None);
        }
        enum RemoteSource {
            Native,
            Nip82(Box<nip82::Nip82ResolvedAsset>),
            Nsite(Box<nsite::NsiteResolvedSite>),
        }
        let (release, artifact_event, remote_source) = if state.offline {
            let package = locked_package.context("offline installs require a lockfile")?;
            let release = load_cached_release(state.root, package)?;
            if let Some(requirement) = &requirement {
                let requirement = VersionReq::parse(requirement)?;
                let version = Version::parse(
                    tag_value(&release, "version").context("cached release has no version")?,
                )?;
                if !requirement.matches(&version) {
                    bail!("cached release does not satisfy requirement {requirement}");
                }
            }
            let artifact_event_id = tag_value(&release, "artifact")
                .context("release has no artifact event")?
                .parse::<EventId>()?;
            let artifact_event = load_cached_artifact(state.root, artifact_event_id)?;
            (release, artifact_event, RemoteSource::Native)
        } else {
            match fetch_verified_release(
                state.client,
                &name,
                publisher.as_deref(),
                requirement.as_deref(),
                state.trusted_publishers,
                locked_package,
                OS,
                ARCH,
                state.platform,
            )
            .await
            {
                Ok(release) => {
                    cache_release(state.root, &release)?;
                    let artifact_event =
                        fetch_verified_artifact_event(state.client, &release).await?;
                    cache_artifact(state.root, &artifact_event)?;
                    (release, artifact_event, RemoteSource::Native)
                }
                Err(native_err) => {
                    if locked_package.is_some() {
                        return Err(native_err);
                    }
                    if let Ok(asset) = fetch_verified_nip82_asset(
                        state.client,
                        &name,
                        publisher.as_deref(),
                        requirement.as_deref(),
                        state.trusted_publishers,
                        OS,
                        ARCH,
                    )
                    .await
                    {
                        (
                            asset.release_event.clone(),
                            asset.asset_event.clone(),
                            RemoteSource::Nip82(Box::new(asset)),
                        )
                    } else if let Ok(site) = fetch_verified_nsite(
                        state.client,
                        &name,
                        publisher.as_deref(),
                        state.trusted_publishers,
                    )
                    .await
                    {
                        (
                            site.event.clone(),
                            site.event.clone(),
                            RemoteSource::Nsite(Box::new(site)),
                        )
                    } else {
                        return Err(native_err);
                    }
                }
            }
        };
        if let Some(spinner) = resolving_spinner {
            spinner.finish(&format!(
                " done in {:.1}s",
                resolve_started.elapsed().as_secs_f32()
            ));
        }
        let (sha256, manifest) = match &remote_source {
            RemoteSource::Nip82(asset) => (asset.sha256.clone(), nip82_manifest(asset)),
            RemoteSource::Nsite(site) => (site.manifest_sha256.clone(), nsite_manifest(site)),
            RemoteSource::Native => resolved_manifest(&release, &artifact_event)?,
        };
        ensure_installable_kind(&manifest)?;
        let expected: Sha256Hash = sha256.parse()?;
        let staging = state.root.join("downloads").join(&sha256);
        fs::create_dir_all(&staging)?;
        let artifact_path = staging.join("artifact");
        if let RemoteSource::Nsite(site) = &remote_source {
            let nsite_files_dir = staging.join("nsite-files");
            fs::create_dir_all(&nsite_files_dir)?;
            let mut server_urls = site.servers.clone();
            if let Ok(discovered) = discover_blossom_servers(state.client, &release.pubkey).await {
                server_urls.extend(discovered);
            }
            server_urls.extend(state.blossom_servers.iter().cloned());
            server_urls.sort();
            server_urls.dedup();
            if server_urls.is_empty() {
                bail!("nsite has no Blossom server URLs");
            }
            let targets = artifact_download_targets(&server_urls);
            let bar = download_progress_bar(format!(
                "Downloading nsite {} ({} file(s))",
                site.host,
                site.files.len()
            ));
            for file in &site.files {
                let rel = file.path.trim_start_matches('/');
                if rel.is_empty() {
                    continue;
                }
                let dest = nsite_files_dir.join(rel);
                let file_hash: Sha256Hash = file.sha256.parse()?;
                if !dest.exists() || Sha256Hash::hash(&fs::read(&dest)?) != file_hash {
                    let bytes = download_matching_blob(&targets, file_hash, &bar)
                        .await
                        .with_context(|| {
                            format!("no Blossom mirror returned {} ({})", file.path, file.sha256)
                        })?;
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&dest, bytes)?;
                }
            }
            bar.finish_and_clear();
            fs::write(&artifact_path, serde_json::to_vec_pretty(&site.event)?)?;
        } else {
            if !artifact_path.exists() {
                if state.offline {
                    bail!("offline artifact cache is missing for SHA-256 {sha256}");
                }
                let urls = collect_artifact_urls(
                    state.client,
                    &release.pubkey,
                    &artifact_event,
                    state.blossom_servers,
                )
                .await;
                if urls.is_empty() {
                    bail!("artifact event has no URL");
                }
                let download_message = format!(
                    "Downloading {}/{} {} ({} mirror(s))",
                    display_publisher(&manifest.publisher),
                    manifest.name,
                    manifest.version,
                    urls.len()
                );
                let interactive = std::io::stderr().is_terminal();
                if !interactive {
                    eprint!("{download_message}...");
                    io::stderr().flush()?;
                }
                if let Some(control) = &state.control {
                    control.set_progress(
                        "downloading",
                        Some(&install_key),
                        Some(format!("{} mirror(s)", urls.len())),
                    );
                }
                let started = Instant::now();
                let server_urls = artifact_download_targets(&urls);
                let bar = download_progress_bar(download_message.clone());
                let bytes = download_matching_blob(&server_urls, expected, &bar).await;
                bar.finish_and_clear();
                let Some(bytes) = bytes else {
                    if interactive {
                        eprintln!("{download_message}... failed");
                    } else {
                        eprintln!(" failed");
                    }
                    bail!("no artifact mirror returned the expected SHA-256");
                };
                if interactive {
                    eprintln!(
                        "{download_message}... done in {:.1}s ({} bytes)",
                        started.elapsed().as_secs_f32(),
                        bytes.len()
                    );
                } else {
                    eprintln!(
                        " done in {:.1}s ({} bytes)",
                        started.elapsed().as_secs_f32(),
                        bytes.len()
                    );
                }
                fs::write(&artifact_path, bytes)?;
            }
            if Sha256Hash::hash(&fs::read(&artifact_path)?) != expected {
                bail!("cached artifact hash does not match release");
            }
        }
        let canonical_key = format!("{}/{}", manifest.publisher, manifest.name);
        for (selected_key, selected_manifest) in &state.selected {
            if manifest
                .conflicts
                .iter()
                .any(|conflict| manifest_satisfies_dependency(selected_manifest, conflict))
                || selected_manifest
                    .conflicts
                    .iter()
                    .any(|conflict| manifest_satisfies_dependency(&manifest, conflict))
            {
                bail!("resolved package conflict between {canonical_key} and {selected_key}");
            }
        }
        state.selected.insert(canonical_key, manifest.clone());
        let dependencies = manifest.dependencies.clone();
        for dependency in dependencies {
            install_remote_package(
                state,
                dependency.name.clone(),
                dependency.publisher,
                Some(dependency.requirement),
            )
            .await?;
        }
        let mut capabilities = state.allowed_capabilities.to_vec();
        if auto_grants_post_install_script(
            state.allow_post_install_from_trusted,
            state.trusted_publishers,
            &manifest.publisher,
            &manifest.post_install,
        ) {
            capabilities.push("post-install-script".into());
        }
        install_with_capabilities_at(
            &manifest,
            &staging.join("manifest.json"),
            Some(state.root),
            Some(state.prefix),
            state.user,
            &capabilities,
        )?;
        println!(
            "{} {}/{} {}",
            green("installed"),
            display_publisher(&manifest.publisher),
            manifest.name,
            manifest.version
        );
        if manifest.name == "npack" {
            eprintln!("Restart any running npack daemon or npack-gui to use the new version.");
        }
        if let Some(control) = &state.control {
            control.set_progress("installed", Some(&install_key), None);
        }
        state.visiting.pop();
        state.installed.push(install_key);
        Ok(())
    })
}

fn tag_value<'a>(event: &'a Event, kind: &str) -> Option<&'a str> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == kind)
        .and_then(Tag::content)
}

/// Every value of a repeatable tag, trimmed and lower-cased.
fn tag_values(event: &Event, kind: &str) -> Vec<String> {
    event
        .tags
        .iter()
        .filter(|tag| tag.kind() == kind)
        .filter_map(Tag::content)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

/// A release's `platform` tags, validated. A platform is a lower-case
/// identifier (`omamobile`, `omarchy`); unknown ones are kept, so a newer
/// publisher can name one this client does not know yet.
fn parse_platforms(event: &Event) -> Result<Vec<String>> {
    let mut platforms = Vec::new();
    for tag in event.tags.iter().filter(|tag| tag.kind() == "platform") {
        let value = tag
            .content()
            .context("release event has a platform tag with no value")?
            .trim()
            .to_ascii_lowercase();
        if value.is_empty()
            || !value
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!("invalid platform tag in release event: {value}");
        }
        if !platforms.contains(&value) {
            platforms.push(value);
        }
    }
    Ok(platforms)
}

fn release_matches_target(event: &Event, target_os: &str, target_arch: &str) -> bool {
    let os = tag_value(event, "os").unwrap_or("any");
    let arch = tag_value(event, "arch").unwrap_or("any");
    (os == "any" || os == target_os) && (arch == "any" || arch == target_arch)
}

/// Whether a release can be used on `target`. A release that names platforms
/// must name this one; a release with no `platform` tags is neutral and stays
/// eligible, so packages that never claimed a platform still install.
fn release_matches_platform(event: &Event, target: Option<&str>) -> bool {
    let Some(target) = target else {
        return true;
    };
    let claimed = tag_values(event, "platform");
    claimed.is_empty()
        || claimed
            .iter()
            .any(|value| value.eq_ignore_ascii_case(target))
}

async fn add_user_relays(client: &Client, user_pubkey: Option<&str>) -> Result<()> {
    let Some(user_pubkey) = user_pubkey else {
        return Ok(());
    };
    let pubkey = PublicKey::parse(user_pubkey)
        .with_context(|| "NIP-65 pubkey must be an npub or 64-character hexadecimal key")?;
    let events = client
        .fetch_events(
            Filter::new()
                .kind(Kind::Custom(10002))
                .author(pubkey)
                .limit(1),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await?;
    let Some(event) = events
        .into_iter()
        .filter(|event| event.verify().is_ok())
        .max_by_key(|event| event.created_at.as_secs())
    else {
        return Ok(());
    };
    for tag in event.tags.iter().filter(|tag| tag.kind() == "r") {
        let values = tag.clone().to_vec();
        let is_write_only = values.get(2).is_some_and(|marker| marker == "write");
        if !is_write_only && let Some(relay) = values.get(1) {
            client.add_relay(relay).await?;
        }
    }
    connect_with_timeout(client).await?;
    Ok(())
}

async fn add_user_write_relays(client: &Client, user_pubkey: Option<&str>) -> Result<()> {
    let Some(user_pubkey) = user_pubkey else {
        return Ok(());
    };
    let pubkey = PublicKey::parse(user_pubkey)
        .with_context(|| "NIP-65 pubkey must be an npub or 64-character hexadecimal key")?;
    let events = client
        .fetch_events(
            Filter::new()
                .kind(Kind::Custom(10002))
                .author(pubkey)
                .limit(1),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await?;
    let Some(event) = events
        .into_iter()
        .filter(|event| event.verify().is_ok())
        .max_by_key(|event| event.created_at.as_secs())
    else {
        return Ok(());
    };
    for tag in event.tags.iter().filter(|tag| tag.kind() == "r") {
        let values = tag.clone().to_vec();
        let is_read_only = values.get(2).is_some_and(|marker| marker == "read");
        if !is_read_only && let Some(relay) = values.get(1) {
            client.add_relay(relay).await?;
        }
    }
    connect_with_timeout(client).await?;
    Ok(())
}

async fn discover_blossom_servers(client: &Client, publisher: &PublicKey) -> Result<Vec<String>> {
    let events = client
        .fetch_events(
            Filter::new()
                .kind(Kind::Custom(10063))
                .author(*publisher)
                .limit(10),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await?;
    let Some(event) = events
        .into_iter()
        .filter(|event| event.verify().is_ok())
        .max_by_key(|event| (event.created_at.as_secs(), event.id.to_hex()))
    else {
        return Ok(Vec::new());
    };
    let mut servers = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "server")
        .filter_map(Tag::content)
        .filter_map(|server| {
            let server = server.trim();
            (!server.is_empty()).then(|| server.trim_end_matches('/').to_owned())
        })
        .collect::<Vec<_>>();
    servers.sort();
    servers.dedup();
    Ok(servers)
}

fn parse_fork_of(event: &Event) -> Result<Option<ForkOf>> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "fork-of")
        .map(|tag| {
            let values = tag.clone().to_vec();
            if values.len() != 4 {
                bail!("invalid fork-of tag in release event");
            }
            let fork = ForkOf {
                publisher: values[1].clone(),
                name: values[2].clone(),
                release: values[3].clone(),
            };
            validate_fork_of(&fork)?;
            Ok(fork)
        })
        .transpose()
}

/// Parses `<publisher>/<name>@<release-event-id>`.
fn parse_fork_reference(reference: &str) -> Result<ForkOf> {
    let (package, release) = reference
        .split_once('@')
        .context("fork reference must be <publisher>/<name>@<release-event-id>")?;
    let (publisher, name) = package
        .split_once('/')
        .context("fork reference must be <publisher>/<name>@<release-event-id>")?;
    let fork = ForkOf {
        publisher: normalize_publisher_reference(publisher),
        name: name.to_owned(),
        release: release.to_owned(),
    };
    validate_fork_of(&fork)?;
    Ok(fork)
}

fn manifest_from_release(event: &Event, artifact: &Path, sha256: &str) -> Result<Manifest> {
    for kind in [
        "d",
        "name",
        "version",
        "os",
        "arch",
        "format",
        "x",
        "artifact",
        "repo",
        "commit",
        "kind",
        "fork-of",
        "summary",
        "description",
        "homepage",
        "license",
        "release-date",
        "icon",
        "release-notes",
        "support",
        "download-size",
        "installed-size",
    ] {
        let count = event.tags.iter().filter(|tag| tag.kind() == kind).count();
        if count > 1 {
            bail!("release event contains duplicate {kind} tags");
        }
    }
    for tag in event.tags.iter() {
        let values = tag.clone().to_vec();
        match tag.kind() {
            "depends" | "conflicts" if values.len() != 3 && values.len() != 4 => {
                bail!("invalid {} tag in release event", tag.kind());
            }
            "post-install" if values.len() != 3 => {
                bail!("invalid post-install tag in release event");
            }
            "install-input" if values.len() != 2 => {
                bail!("invalid install-input tag in release event");
            }
            _ => {}
        }
    }
    let dependency_tags = event.tags.iter().filter(|tag| tag.kind() == "depends");
    let dependencies = dependency_tags
        .filter_map(|tag| {
            let values = tag.clone().to_vec();
            (values.len() >= 3).then(|| Dependency {
                publisher: (values.len() >= 4).then(|| values[1].clone()),
                name: if values.len() >= 4 {
                    values[2].clone()
                } else {
                    values[1].clone()
                },
                requirement: if values.len() >= 4 {
                    values[3].clone()
                } else {
                    values[2].clone()
                },
            })
        })
        .collect::<Vec<_>>();
    let conflicts = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "conflicts")
        .filter_map(|tag| {
            let values = tag.clone().to_vec();
            (values.len() >= 3).then(|| Dependency {
                publisher: (values.len() >= 4).then(|| values[1].clone()),
                name: if values.len() >= 4 {
                    values[2].clone()
                } else {
                    values[1].clone()
                },
                requirement: if values.len() >= 4 {
                    values[3].clone()
                } else {
                    values[2].clone()
                },
            })
        })
        .collect::<Vec<_>>();
    let runtime_requires = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "requires")
        .filter_map(Tag::content)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let provides = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "provides")
        .filter_map(Tag::content)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let post_install = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "post-install")
        .filter_map(|tag| {
            let values = tag.clone().to_vec();
            (values.len() >= 3).then(|| PostInstallAction {
                action: values[1].clone(),
                path: values[2].clone().into(),
            })
        })
        .collect();
    let install_inputs = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "install-input")
        .filter_map(Tag::content)
        .map(serde_json::from_str::<InstallInput>)
        .collect::<Result<Vec<_>, _>>()?;
    validate_install_inputs(&install_inputs)?;
    validate_dependency_declarations(&dependencies)?;
    validate_dependency_declarations(&conflicts)?;
    validate_capability_declarations(&runtime_requires, "runtime requirement")?;
    validate_capability_declarations(&provides, "provided capability")?;
    let repo = tag_value(event, "repo").map(str::to_owned);
    if let Some(repo) = &repo {
        validate_repo_reference(repo)?;
    }
    let commit = tag_value(event, "commit").map(str::to_owned);
    if let Some(commit) = &commit
        && (commit.is_empty() || commit.chars().any(char::is_whitespace))
    {
        bail!("release commit must be a non-empty commit identifier");
    }
    let kind = tag_value(event, "kind").map(str::to_owned);
    if let Some(kind) = &kind {
        validate_artifact_kind(kind)?;
    }
    let fork_of = parse_fork_of(event)?;
    let platforms = parse_platforms(event)?;
    Ok(Manifest {
        app: AppMetadata {
            install_inputs,
            ..app_metadata_from_event(event)
        },
        publisher: event.pubkey.to_hex(),
        name: tag_value(event, "name")
            .context("release has no name")?
            .into(),
        version: tag_value(event, "version")
            .context("release has no version")?
            .into(),
        artifact: artifact
            .file_name()
            .context("artifact has no filename")?
            .into(),
        sha256: sha256.into(),
        dependencies,
        conflicts,
        artifact_event: tag_value(event, "artifact").map(str::to_owned),
        repo,
        commit,
        os: tag_value(event, "os").unwrap_or("any").into(),
        arch: tag_value(event, "arch").unwrap_or("any").into(),
        format: tag_value(event, "format").unwrap_or("opaque").into(),
        platforms,
        kind,
        fork_of,
        runtime_requires,
        provides,
        post_install,
    })
}

/// The local package catalogue (Phase 4 of the roadmap): a durable,
/// explicitly-rebuilt (`npack refresh`) snapshot of every release and
/// revocation event seen on the configured relays, so `npack search` and
/// `npack info` can browse locally without a relay round trip on every
/// call. Unlike the per-query cache this replaces, it is not query-scoped
/// and has no age-based expiry -- staleness is the user's call, made by
/// running `npack refresh` again.
#[derive(Debug, Serialize, Deserialize)]
struct Catalogue {
    created_at: u64,
    releases: Vec<Event>,
    revocations: Vec<Event>,
    #[serde(default)]
    nip82_events: Vec<Event>,
    #[serde(default)]
    nsite_events: Vec<Event>,
}

fn revocation_pairs(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| {
            tag_value(event, "e").map(|release| (event.pubkey.to_hex(), release.to_owned()))
        })
        .collect()
}

fn catalogue_path(root: &Path) -> PathBuf {
    root.join("catalogue.json")
}

fn load_catalogue(root: &Path) -> Result<Option<Catalogue>> {
    let path = catalogue_path(root);
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
            format!("parsing local catalogue {}", path.display())
        })?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Saves a freshly downloaded catalogue, unless that would replace a real one
/// with nothing. Relays that cannot be reached do not fail the download: they
/// just return no events, and writing that down would wipe out everything the
/// person could browse. In that case the old catalogue stays and the caller
/// gets an error saying why.
fn save_refreshed_catalogue(root: &Path, fresh: &Catalogue) -> Result<()> {
    if fresh.releases.is_empty()
        && fresh.nip82_events.is_empty()
        && fresh.nsite_events.is_empty()
        && load_catalogue(root).ok().flatten().is_some_and(|old| {
            !old.releases.is_empty() || !old.nip82_events.is_empty() || !old.nsite_events.is_empty()
        })
    {
        bail!("the relays returned no releases (are they reachable?); keeping the previous list");
    }
    // Keep what an earlier download found: relays drop old events, and a
    // release should not vanish from the list just because they did.
    let mut merged = Catalogue {
        created_at: fresh.created_at,
        releases: fresh.releases.clone(),
        revocations: fresh.revocations.clone(),
        nip82_events: fresh.nip82_events.clone(),
        nsite_events: fresh.nsite_events.clone(),
    };
    if let Ok(Some(old)) = load_catalogue(root) {
        merge_events(&mut merged.releases, old.releases);
        merge_events(&mut merged.revocations, old.revocations);
        merge_events(&mut merged.nip82_events, old.nip82_events);
        merge_events(&mut merged.nsite_events, old.nsite_events);
    }
    save_catalogue(root, &merged)
}

/// Appends the events of `extra` that `events` does not already hold.
fn merge_events(events: &mut Vec<Event>, extra: Vec<Event>) {
    let known: HashSet<EventId> = events.iter().map(|event| event.id).collect();
    events.extend(extra.into_iter().filter(|event| !known.contains(&event.id)));
}

fn save_catalogue(root: &Path, catalogue: &Catalogue) -> Result<()> {
    let path = catalogue_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec(catalogue)?)?;
    Ok(())
}

/// Fetches every release and revocation event from `relays` (plus the
/// relays in `user_pubkey`'s NIP-65 list, if any) -- the same broad,
/// unfiltered-by-query fetch `npack refresh` persists and a live
/// (`--refresh`/`--no-cache`) `npack search` uses directly.
async fn fetch_catalogue_from_relays(
    relays: &[String],
    user_pubkey: Option<&str>,
) -> Result<Catalogue> {
    let spinner = Spinner::start(format!("Querying {} Nostr relay(s)...", relays.len()));
    let started = Instant::now();
    let client = Client::default();
    for relay in relays {
        client
            .add_relay(relay)
            .await
            .with_context(|| format!("adding relay {relay}"))?;
    }
    connect_with_timeout(&client).await?;
    add_user_relays(&client, user_pubkey).await?;
    let events = fetch_events_paged(&client, Filter::new().kind(Kind::Custom(RELEASE_KIND)))
        .await
        .context("querying Nostr relays")?;
    let revocation_events =
        fetch_events_paged(&client, Filter::new().kind(Kind::Custom(REVOCATION_KIND)))
            .await?
            .into_iter()
            .filter(|event| event.verify().is_ok())
            .filter(revocation_event_is_v1)
            .collect::<Vec<_>>();
    let mut nip82_events = Vec::new();
    for kind in [nip82::APP_KIND, nip82::RELEASE_KIND, nip82::ASSET_KIND] {
        if let Ok(found) = fetch_events_paged(&client, Filter::new().kind(Kind::Custom(kind))).await
        {
            nip82_events.extend(found.into_iter().filter(|event| event.verify().is_ok()));
        }
    }
    let mut nsite_events = Vec::new();
    for kind in [nsite::NAMED_KIND, nsite::ROOT_KIND] {
        if let Ok(found) = fetch_events_paged(&client, Filter::new().kind(Kind::Custom(kind))).await
        {
            nsite_events.extend(found.into_iter().filter(|event| event.verify().is_ok()));
        }
    }
    // Only query NIP-09 deletions for authors who actually published NIP-82 or
    // nsite events so general social relays don't page through all global note
    // deletions.
    let mut authors: Vec<PublicKey> = nip82_events
        .iter()
        .chain(nsite_events.iter())
        .map(|e| e.pubkey)
        .collect();
    authors.sort();
    authors.dedup();
    if !authors.is_empty()
        && let Ok(deletions) = fetch_events_paged(
            &client,
            Filter::new()
                .kind(Kind::Custom(nip82::DELETION_KIND))
                .authors(authors),
        )
        .await
    {
        for del in deletions.into_iter().filter(|e| e.verify().is_ok()) {
            nip82_events.push(del.clone());
            nsite_events.push(del);
        }
    }
    spinner.finish(&format!(" done in {:.1}s", started.elapsed().as_secs_f32()));
    client.disconnect().await;
    Ok(Catalogue {
        created_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        releases: events,
        revocations: revocation_events,
        nip82_events,
        nsite_events,
    })
}

/// Shows a package's known releases from the local catalogue: publisher(s),
/// the latest version per publisher/os/arch combination, and revocation
/// state. Reads only `npack refresh`'s catalogue, never a relay -- there is
/// no `--refresh` escape hatch here, unlike `search`, since a single
/// package's full picture (all its platform variants) is exactly what the
/// catalogue is for.
///
/// AppStream fields (summary, description, homepage, ...) are not shown:
/// release events don't currently carry them (Phase 1's `app` manifest
/// metadata is used for `npack appstream` locally, but publishing it to
/// Nostr tags is unstarted future work), so there is nothing here to read.
struct CatalogueEntry {
    publisher: String,
    version: Version,
    os: String,
    arch: String,
    release_event_id: String,
    revoked: bool,
    kind: Option<String>,
    fork_of: Option<ForkOf>,
}

/// Filters a catalogue down to every valid, non-superseded-by-nothing (i.e.
/// every version is kept, not just the latest) release matching `name` and,
/// if given, `publisher`, sorted by publisher then newest version first.
/// Pulled out of `info_command` so the matching/filtering logic is
/// unit-testable without printing anything.
fn catalogue_entries_for(
    catalogue: &Catalogue,
    publisher: Option<&str>,
    name: &str,
) -> Vec<CatalogueEntry> {
    let revoked = revocation_pairs(&catalogue.revocations);
    let mut entries = Vec::new();
    for event in &catalogue.releases {
        if event.verify().is_err() || !release_event_is_v1(event) {
            continue;
        }
        let Some(event_name) = tag_value(event, "name") else {
            continue;
        };
        if event_name != name {
            continue;
        }
        let event_publisher = event.pubkey.to_hex();
        if publisher.is_some_and(|publisher| publisher != event_publisher) {
            continue;
        }
        let Some(version_text) = tag_value(event, "version") else {
            continue;
        };
        let Ok(version) = Version::parse(version_text) else {
            continue;
        };
        let is_revoked = revoked.iter().any(|(revoked_publisher, release_id)| {
            revoked_publisher == &event_publisher && release_id == &event.id.to_hex()
        });
        entries.push(CatalogueEntry {
            publisher: event_publisher,
            version,
            os: tag_value(event, "os").unwrap_or("any").to_owned(),
            arch: tag_value(event, "arch").unwrap_or("any").to_owned(),
            release_event_id: event.id.to_hex(),
            revoked: is_revoked,
            kind: tag_value(event, "kind").map(str::to_owned),
            fork_of: parse_fork_of(event).ok().flatten(),
        });
    }
    entries.sort_by(|a, b| {
        a.publisher
            .cmp(&b.publisher)
            .then(b.version.cmp(&a.version))
    });
    entries
}

fn info_command(reference: &str, trusted_publishers: &[String], root: &Path) -> Result<()> {
    let catalogue =
        load_catalogue(root)?.context("no local catalogue found; run `npack refresh` first")?;
    let (publisher, name) = reference
        .split_once('/')
        .map_or((None, reference), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });

    let entries = catalogue_entries_for(&catalogue, publisher.as_deref(), name);
    if entries.is_empty() {
        bail!("no release named {name} found in the local catalogue; try `npack refresh`");
    }

    println!("{name}");
    let mut seen_publishers = HashSet::new();
    for entry in &entries {
        if seen_publishers.insert(entry.publisher.clone()) {
            let trust_note = if trusted_publishers.is_empty() {
                String::new()
            } else if trusted_publishers.contains(&entry.publisher) {
                format!(" ({})", green("trusted"))
            } else {
                format!(" ({})", yellow("not in trusted-publisher list"))
            };
            println!(
                "  publisher {}{trust_note}",
                display_publisher(&entry.publisher)
            );
        }
        let status = if entry.revoked {
            format!(" [{}]", red("REVOKED"))
        } else {
            String::new()
        };
        println!(
            "    {} {}/{} {}{status}",
            entry.version, entry.os, entry.arch, entry.release_event_id
        );
        if let Some(kind) = entry.kind.as_deref().filter(|kind| *kind != "package") {
            println!("      kind: {kind}");
        }
        if let Some(fork) = &entry.fork_of {
            println!(
                "      fork of {}/{} {}",
                display_publisher(&fork.publisher),
                fork.name,
                fork.release
            );
        }
    }
    Ok(())
}

async fn refresh_command(relays: &[String], user_pubkey: Option<&str>, root: &Path) -> Result<()> {
    let catalogue = fetch_catalogue_from_relays(relays, user_pubkey).await?;
    let releases = catalogue.releases.len();
    let nip82_apps = nip82::resolve_nip82_events(&catalogue.nip82_events, OS, ARCH, &[]).len();
    let nsites = nsite::resolve_nsite_events(&catalogue.nsite_events, &[]).len();
    let revocations = catalogue.revocations.len();
    save_refreshed_catalogue(root, &catalogue)?;
    println!(
        "refreshed local catalogue: {releases} release(s), {nip82_apps} NIP-82 asset(s), {nsites} nsite(s), {revocations} revocation(s) from {} relay(s)",
        relays.len()
    );
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
struct SearchResult {
    release_event_id: String,
    publisher: String,
    name: String,
    version: String,
    sha256: String,
    content: String,
    /// Platforms the release targets (`platform` tags), for example
    /// `omamobile`; empty when it makes no claim.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    platforms: Vec<String>,
    kind: Option<String>,
    fork_of: Option<ForkOf>,
    /// Store-listing metadata (summary, categories, icon, ...), already
    /// sanitised; absent when the release published none.
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<AppListing>,
    /// When the release event was published (Unix seconds), for "recently
    /// updated" views. Publisher-set, so ordering by it is a convenience, not
    /// a guarantee.
    published_at: u64,
    /// Whether this release's os/arch tags fit the machine npack runs on.
    compatible: bool,
    /// Technical facts from the signed event that tell a person what
    /// installing does (post-install actions, requirements, source). Absent
    /// when the release declares none.
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<ReleaseDetails>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    provides: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
struct ReleaseDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    /// Other packages this one needs, as "name requirement" (or
    /// "publisher/name requirement" when the publisher is named).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    depends: Vec<String>,
    /// Libraries and capabilities it needs on the system.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    requires: Vec<String>,
    /// What the install does besides unpacking files, as "action path".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    post_install: Vec<String>,
}

/// Capabilities implied by "action path" post-install entries. Shared by the
/// catalogue update check and the live resolver so both offer the same
/// approval before an update.
fn post_install_capabilities<'a>(actions: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut capabilities: Vec<String> = actions
        .filter_map(|action| match action.split_whitespace().next() {
            Some("register-service") => Some("service-manager".to_string()),
            Some("run-script") => Some("post-install-script".to_string()),
            _ => None,
        })
        .collect();
    capabilities.sort();
    capabilities.dedup();
    capabilities
}

/// Whether the user's opt-in policy lets this publisher run a post-install
/// script without asking for the capability again. Requires an explicit
/// trusted-publisher entry; an empty trust list trusts nobody.
fn auto_grants_post_install_script(
    allow: bool,
    trusted_publishers: &[String],
    publisher: &str,
    actions: &[PostInstallAction],
) -> bool {
    allow
        && actions.iter().any(|action| action.action == "run-script")
        && trusted_publishers.iter().any(|trusted| {
            normalize_publisher_reference(trusted) == normalize_publisher_reference(publisher)
        })
}

/// Reads the facts a person should see before installing straight from the
/// release event's tags (lenient: anything malformed is skipped).
fn release_details(event: &Event) -> Option<ReleaseDetails> {
    let list = |kind: &str| -> Vec<String> {
        event
            .tags
            .iter()
            .filter(|tag| tag.kind() == kind)
            .filter_map(Tag::content)
            .map(|text| text.chars().take(200).collect())
            .collect()
    };
    let depends = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "depends")
        .filter_map(|tag| {
            let values = tag.clone().to_vec();
            match values.len() {
                3 => Some(format!("{} {}", values[1], values[2])),
                4.. => Some(format!(
                    "{}/{} {}",
                    short_hex(&values[1]),
                    values[2],
                    values[3]
                )),
                _ => None,
            }
        })
        .map(|text: String| text.chars().take(200).collect())
        .collect();
    let post_install = event
        .tags
        .iter()
        .filter(|tag| tag.kind() == "post-install")
        .filter_map(|tag| {
            let values = tag.clone().to_vec();
            (values.len() >= 3).then(|| {
                format!("{} {}", values[1], values[2])
                    .chars()
                    .take(200)
                    .collect()
            })
        })
        .collect();
    let details = ReleaseDetails {
        repo: tag_value(event, "repo").map(|text| text.chars().take(200).collect()),
        commit: tag_value(event, "commit").map(|text| text.chars().take(64).collect()),
        depends,
        requires: list("requires"),
        post_install,
    };
    (details != ReleaseDetails::default()).then_some(details)
}

fn short_hex(key: &str) -> String {
    key.chars().take(8).collect()
}

/// Keeps only the newest event for each publisher, name, version, os and arch.
/// A publisher can fix a listing by publishing the same release again; the
/// older event must not also show up as a duplicate row. Order of first
/// appearance is kept.
fn newest_per_release(events: Vec<Event>) -> Vec<Event> {
    let key = |event: &Event| {
        (
            event.pubkey.to_hex(),
            tag_value(event, "name").unwrap_or_default().to_owned(),
            tag_value(event, "version").unwrap_or_default().to_owned(),
            tag_value(event, "os").unwrap_or_default().to_owned(),
            tag_value(event, "arch").unwrap_or_default().to_owned(),
        )
    };
    let mut order = Vec::<(String, String, String, String, String)>::new();
    let mut newest = HashMap::<(String, String, String, String, String), Event>::new();
    for event in events {
        let k = key(&event);
        match newest.get(&k) {
            None => {
                order.push(k.clone());
                newest.insert(k, event);
            }
            Some(existing) if (event.created_at, event.id) > (existing.created_at, existing.id) => {
                newest.insert(k, event);
            }
            Some(_) => {}
        }
    }
    order
        .into_iter()
        .filter_map(|k| newest.remove(&k))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn search_releases(
    query: &str,
    relays: &[String],
    trusted_publishers: &[String],
    user_pubkey: Option<&str>,
    refresh: bool,
    no_cache: bool,
    kind: Option<&str>,
    platform: Option<&str>,
    options: &SearchOptions,
    root: &Path,
    json_output: bool,
) -> Result<()> {
    let matched: Vec<SearchResult> = search_matching_releases(
        query,
        relays,
        trusted_publishers,
        user_pubkey,
        refresh,
        no_cache,
        root,
    )
    .await?
    .into_iter()
    .filter(|result| kind.is_none_or(|kind| result.kind.as_deref().unwrap_or("package") == kind))
    .filter(|result| {
        platform.is_none_or(|platform| {
            result
                .platforms
                .iter()
                .any(|value| value.eq_ignore_ascii_case(platform))
        })
    })
    .collect();
    let results = apply_search_options(matched, options);
    if json_output {
        println!("{}", serde_json::to_string(&results)?);
        return Ok(());
    }
    for result in results {
        let mut line = format!(
            "{} {} {}",
            result.release_event_id,
            display_publisher(&result.publisher),
            result.content
        );
        if let Some(kind) = result.kind.as_deref().filter(|kind| *kind != "package") {
            line.push_str(&format!(" [{kind}]"));
        }
        if let Some(fork) = &result.fork_of {
            line.push_str(&format!(
                " (fork of {}/{})",
                display_publisher(&fork.publisher),
                fork.name
            ));
        }
        println!("{line}");
    }
    Ok(())
}

async fn search_matching_releases(
    query: &str,
    relays: &[String],
    trusted_publishers: &[String],
    user_pubkey: Option<&str>,
    refresh: bool,
    no_cache: bool,
    root: &Path,
) -> Result<Vec<SearchResult>> {
    // Phase 4: browsing reads the local catalogue by default rather than
    // querying relays on every call. `--no-cache` does a one-off live query
    // without touching the catalogue file; `--refresh` rebuilds the
    // catalogue from relays first (like running `npack refresh`) and then
    // searches the fresh result.
    let catalogue = if no_cache {
        if relays.is_empty() {
            bail!("no relays configured; pass --relay or configure [network].relays");
        }
        fetch_catalogue_from_relays(relays, user_pubkey).await?
    } else if refresh {
        if relays.is_empty() {
            bail!("no relays configured; pass --relay or configure [network].relays");
        }
        let catalogue = fetch_catalogue_from_relays(relays, user_pubkey).await?;
        save_refreshed_catalogue(root, &catalogue)?;
        catalogue
    } else {
        let catalogue = load_catalogue(root)?.context(
            "no local catalogue found; run `npack refresh` first, or pass --refresh/--no-cache to query relays directly",
        )?;
        let age = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|now| now.as_secs().saturating_sub(catalogue.created_at))
            .unwrap_or_default();
        eprintln!(
            "Searching local catalogue ({} old; run `npack refresh` to update)",
            human_age(age)
        );
        if age >= CATALOGUE_STALE_SECS {
            eprintln!(
                "That is a while ago: new software and updated listings only appear after \
                 `npack refresh` (or add --refresh to this command)."
            );
        }
        catalogue
    };
    let revoked = revocation_pairs(&catalogue.revocations);
    let events = catalogue.releases;
    let query = query.to_ascii_lowercase();
    let mut latest_versions = HashMap::<(String, String), Version>::new();
    let mut matches = Vec::new();
    for event in events {
        if !trusted_publishers.is_empty()
            && !trusted_publishers
                .iter()
                .any(|trusted| trusted == &event.pubkey.to_hex())
        {
            continue;
        }
        if revoked.iter().any(|(publisher, release_id)| {
            publisher == &event.pubkey.to_hex() && release_id == &event.id.to_hex()
        }) {
            continue;
        }
        let name_matches = event.tags.iter().any(|tag| {
            tag.kind() == "name"
                && tag
                    .content()
                    .map(|name| name.to_ascii_lowercase().contains(&query))
                    .unwrap_or(false)
        }) || {
            // Also match what the store listing says, so searching "editor"
            // or "photo" finds apps by what they do, not just their name.
            let app = app_metadata_from_event(&event);
            app.summary
                .as_deref()
                .is_some_and(|summary| summary.to_ascii_lowercase().contains(&query))
                || app
                    .categories
                    .iter()
                    .any(|category| category.to_ascii_lowercase().contains(&query))
        };
        if !name_matches || event.verify().is_err() || !release_event_is_v1(&event) {
            continue;
        }
        let Some(name) = tag_value(&event, "name") else {
            continue;
        };
        let Some(version_text) = tag_value(&event, "version") else {
            continue;
        };
        let Ok(version) = Version::parse(version_text) else {
            continue;
        };
        let key = (event.pubkey.to_hex(), name.to_owned());
        if latest_versions
            .get(&key)
            .is_none_or(|latest| &version >= latest)
        {
            latest_versions.insert(key, version);
        }
        matches.push(event);
    }
    let matches = newest_per_release(matches);
    let mut results = Vec::new();
    for event in matches {
        let name = tag_value(&event, "name").unwrap_or_default();
        let version = tag_value(&event, "version").unwrap_or_default();
        let key = (event.pubkey.to_hex(), name.to_owned());
        if latest_versions
            .get(&key)
            .is_some_and(|latest| latest == &Version::parse(version).unwrap())
        {
            results.push(SearchResult {
                release_event_id: event.id.to_hex(),
                publisher: event.pubkey.to_hex(),
                name: name.to_owned(),
                version: version.to_owned(),
                sha256: tag_value(&event, "x").unwrap_or_default().to_owned(),
                content: event.content.clone(),
                platforms: tag_values(&event, "platform"),
                kind: tag_value(&event, "kind").map(str::to_owned),
                fork_of: parse_fork_of(&event).ok().flatten(),
                app: Some(AppListing::from_app(&app_metadata_from_event(&event)))
                    .filter(|listing| !listing.is_empty()),
                published_at: event.created_at.as_secs(),
                compatible: release_matches_target(&event, OS, ARCH),
                details: release_details(&event),
                provides: event
                    .tags
                    .iter()
                    .filter(|tag| tag.kind() == "provides")
                    .filter_map(Tag::content)
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    let mut nip82_seen = HashSet::<(String, String)>::new();
    for asset in nip82::resolve_nip82_events(&catalogue.nip82_events, OS, ARCH, trusted_publishers)
    {
        if !nip82_seen.insert((asset.publisher.clone(), asset.identifier.clone())) {
            continue;
        }
        let matches_query = query.is_empty()
            || asset.identifier.to_ascii_lowercase().contains(&query)
            || asset
                .display_name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(&query))
            || asset
                .summary
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(&query))
            || asset
                .categories
                .iter()
                .any(|c| c.to_ascii_lowercase().contains(&query));
        if matches_query {
            results.push(nip82_search_result(&asset));
        }
    }
    for site in nsite::resolve_nsite_events(&catalogue.nsite_events, trusted_publishers) {
        let matches_query = query.is_empty()
            || site.host.to_ascii_lowercase().contains(&query)
            || site
                .dtag
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(&query))
            || site
                .title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(&query))
            || site
                .description
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(&query));
        if matches_query {
            results.push(nsite_search_result(&site));
        }
    }
    Ok(results)
}

// npackd: a local JSON-RPC-over-Unix-socket service exposing the core
// operations a GUI store or other tool needs (Phase 2 of the roadmap), so
// clients do not need to understand Nostr, Blossom, or .npk internals.
// Requests and responses are newline-delimited JSON:
//   {"id": 1, "method": "ListInstalled", "params": {"user": true}}
//   {"id": 1, "result": [...]}
// Install and Update run synchronously (the response carries the final
// result) unless params include "async": true, in which case they return
// {"transaction_id": N} immediately and the caller polls GetTransaction.
// CancelTransaction is cooperative: it is only checked between packages in a
// dependency graph or update loop, never mid-download or mid-install of a
// package already in progress, so a cancelled transaction cannot leave the
// store half-installed.

#[derive(Debug, Deserialize)]
struct DaemonRequest {
    id: u64,
    method: String,
    #[serde(default)]
    params: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct DaemonResponse {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Stable machine-readable category for `error` (additive; `error` keeps
    /// the full human text). See `daemon_error_code`.
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<&'static str>,
}

/// Maps an error message to a stable, documented category so a GUI can show
/// its own friendly wording and offer the right action (retry, open
/// settings, trust the publisher) instead of printing a raw error string.
fn daemon_error_code(message: &str) -> &'static str {
    let message = message.to_lowercase();
    let has = |needle: &str| message.contains(needle);
    if message.starts_with("unknown method") {
        "unknown_method"
    } else if message.starts_with("invalid ") && has(" params") {
        "invalid_params"
    } else if has("nip-05 lookup failed") {
        "nip05_failed"
    } else if has("invalid publisher key")
        || has("invalid relay ")
        || has("invalid blossom server ")
    {
        "invalid_input"
    } else if has("not authorized") || has("cannot authorize") {
        "not_authorized"
    } else if has("does not contain .npack/manifest.json") || has("is not a .npk file") {
        "not_a_package"
    } else if has("isn't available for everyone") {
        "unsupported_here"
    } else if has("no relays configured") {
        "no_relays"
    } else if has("no blossom servers configured") {
        "no_blossom_servers"
    } else if has("timed out connecting") || has("are they reachable") {
        "relay_unreachable"
    } else if has("another npack operation is already in progress") {
        "store_busy"
    } else if has("untrusted publisher") || has("not in the trusted publisher list") {
        "publisher_untrusted"
    } else if has("returned the expected sha-256") {
        "download_failed"
    } else if has("installation cancelled") || has("update cancelled") {
        "cancelled"
    } else if has("no local catalogue found") {
        "no_catalogue"
    } else if has("invalid sort") {
        "invalid_input"
    } else if has("is recorded to roll back to") {
        "no_rollback"
    } else if has("cannot roll back")
        || has("refusing to roll back")
        || has("cannot be verified offline")
        || has("stored archive")
    {
        "rollback_blocked"
    } else if has("has no store icon") {
        "no_icon"
    } else if has("is not installed") || has("no release named") || has("no verified release") {
        "not_found"
    } else {
        "internal"
    }
}

impl DaemonResponse {
    fn ok(id: u64, result: serde_json::Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
            error_code: None,
        }
    }

    fn err(id: u64, error: impl std::fmt::Display) -> Self {
        let message = error.to_string();
        Self {
            id,
            result: None,
            error_code: Some(daemon_error_code(&message)),
            error: Some(message),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaemonRole {
    User,
    System,
}

fn daemon_socket_path(override_path: Option<PathBuf>, role: DaemonRole) -> PathBuf {
    override_path.unwrap_or_else(|| match role {
        DaemonRole::User => dirs::runtime_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("npackd.sock"),
        DaemonRole::System => PathBuf::from("/run/npackd.sock"),
    })
}

/// Reads the process's effective uid from `/proc/self/status`, matching the
/// project's existing dependency-free `/proc` conventions rather than
/// pulling in `libc` just for `geteuid()`.
fn current_uid() -> Option<u32> {
    let contents = fs::read_to_string("/proc/self/status").ok()?;
    let line = contents
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Maps an npackd RPC method to the PolicyKit action id that gates it when
/// requested by a non-root peer of the system daemon. Read-only methods and
/// transaction bookkeeping (`GetTransaction`/`CancelTransaction`) need no
/// gate: cancelling only flips a flag the transaction's own install/update
/// loop already checks, and the mutation it might stop was itself gated
/// when the transaction started.
fn polkit_action_for_method(method: &str) -> Option<&'static str> {
    match method {
        "Install" => Some("io.npack.install"),
        // A file on this computer is installed like any other package.
        "InstallLocal" => Some("io.npack.install"),
        "Remove" => Some("io.npack.remove"),
        "Update" => Some("io.npack.update"),
        // Switching to another stored version is a package change like an update.
        "Rollback" => Some("io.npack.update"),
        // Editing trust or network settings on the system daemon changes what
        // root will install, so it is gated like a mutation.
        "AddTrustedPublisher" | "RemoveTrustedPublisher" | "SaveConfig" => {
            Some("io.npack.configure")
        }
        _ => None,
    }
}

/// Whether `method` needs a PolicyKit authorization check for this peer,
/// and if so, which action id to check. Root peers of the system daemon are
/// already fully privileged and never gated; the user daemon never gates.
fn required_authorization(role: DaemonRole, peer_uid: u32, method: &str) -> Option<&'static str> {
    if role != DaemonRole::System || peer_uid == 0 {
        return None;
    }
    polkit_action_for_method(method)
}

/// Asks the system's `pkcheck` (part of PolicyKit) whether `pid` is
/// authorized for `action_id`, shelling out rather than talking to
/// `org.freedesktop.PolicyKit1.Authority` over D-Bus directly to avoid a
/// D-Bus client dependency for a single request/response check.
async fn authorize_system_action(action_id: &str, pid: Option<u32>) -> Result<()> {
    let pid = pid.context("cannot authorize a request with no peer process id")?;
    let output = tokio::process::Command::new("pkcheck")
        .args([
            "--action-id",
            action_id,
            "--process",
            &pid.to_string(),
            "--allow-user-interaction",
        ])
        .output()
        .await
        .context("running pkcheck (is polkit installed?)")?;
    if output.status.success() {
        Ok(())
    } else {
        let reason = String::from_utf8_lossy(&output.stderr);
        bail!(
            "not authorized for {action_id}: {}",
            reason.trim().lines().next().unwrap_or("denied")
        );
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum TransactionStatus {
    Running,
    Succeeded {
        result: serde_json::Value,
    },
    Failed {
        error: String,
        error_code: &'static str,
    },
    Cancelled,
}

/// Snapshot of what a running transaction is doing right now. Updated at
/// package-level checkpoints in the install path (connecting, resolving a
/// package, downloading its artifact, finishing its install) -- not
/// per-byte download progress.
#[derive(Debug, Clone, Default, Serialize)]
struct InstallProgress {
    stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

/// Shared per-transaction cancellation flag and progress snapshot, threaded
/// through `InstallRefOptions`/`ResolverState` into the install path.
struct TransactionControl {
    cancel: AtomicBool,
    progress: std::sync::Mutex<InstallProgress>,
}

impl TransactionControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            progress: std::sync::Mutex::new(InstallProgress::default()),
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn set_progress(&self, stage: &str, package: Option<&str>, detail: Option<String>) {
        if let Ok(mut progress) = self.progress.lock() {
            *progress = InstallProgress {
                stage: stage.to_owned(),
                package: package.map(str::to_owned),
                detail,
            };
        }
    }

    fn snapshot(&self) -> InstallProgress {
        self.progress
            .lock()
            .map(|progress| progress.clone())
            .unwrap_or_default()
    }
}

struct TransactionEntry {
    status: TransactionStatus,
    control: Arc<TransactionControl>,
}

/// (when it ran, which request it answered, its findings)
type DoctorCacheEntry = (
    std::time::Instant,
    (bool, bool, Option<PathBuf>),
    Vec<Finding>,
);

struct DaemonState {
    /// Live config. Trust and network settings edited over RPC are written
    /// back to `config_path` and swapped in here, so later requests see them
    /// without a daemon restart.
    config: std::sync::RwLock<Config>,
    config_path: Option<PathBuf>,
    /// Modification time of `config_path` as last read or written by the
    /// daemon, so edits made elsewhere (`npack trust`, a text editor) are
    /// picked up on the next request instead of being missed or overwritten.
    config_mtime: std::sync::Mutex<Option<std::time::SystemTime>>,
    /// Verified publisher names (NIP-05) looked up recently, so a GUI listing
    /// the same publishers repeatedly does not re-query relays and domains.
    identities: std::sync::Mutex<HashMap<String, (std::time::Instant, PublisherIdentity)>>,
    /// Serialises `RunDoctor` and holds its last result for a few seconds.
    doctor_gate: tokio::sync::Mutex<()>,
    /// One catalogue download at a time: a second `RefreshCatalogue` waits for
    /// the first and then finds a fresh catalogue instead of fetching again.
    refresh_gate: tokio::sync::Mutex<()>,
    doctor_cache: std::sync::Mutex<Option<DoctorCacheEntry>>,
    role: DaemonRole,
    transactions: std::sync::Mutex<HashMap<u64, TransactionEntry>>,
    next_transaction_id: AtomicU64,
    web_uploads: std::sync::Mutex<HashMap<String, PathBuf>>,
    web_uploads_in_use: std::sync::Mutex<HashSet<String>>,
}

impl Drop for DaemonState {
    fn drop(&mut self) {
        if let Ok(uploads) = self.web_uploads.get_mut() {
            for path in uploads.values() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

impl DaemonState {
    fn new(config: Config, role: DaemonRole) -> Self {
        Self::with_config_path(config, role, config_file_path())
    }

    fn with_config_path(config: Config, role: DaemonRole, config_path: Option<PathBuf>) -> Self {
        let config_mtime = std::sync::Mutex::new(config_modified(config_path.as_deref()));
        Self {
            config: std::sync::RwLock::new(config),
            config_path,
            config_mtime,
            identities: std::sync::Mutex::new(HashMap::new()),
            doctor_gate: tokio::sync::Mutex::new(()),
            refresh_gate: tokio::sync::Mutex::new(()),
            doctor_cache: std::sync::Mutex::new(None),
            role,
            transactions: std::sync::Mutex::new(HashMap::new()),
            next_transaction_id: AtomicU64::new(1),
            web_uploads: std::sync::Mutex::new(HashMap::new()),
            web_uploads_in_use: std::sync::Mutex::new(HashSet::new()),
        }
    }

    /// Re-reads `config.toml` if something else changed it since the daemon
    /// last looked. A file that no longer parses (mid-edit) keeps the
    /// previous config rather than dropping the trust list.
    fn reload_config_if_changed(&self) {
        let Some(path) = &self.config_path else {
            return;
        };
        let modified = config_modified(Some(path));
        let (Ok(mut seen), Some(_)) = (self.config_mtime.lock(), modified) else {
            return;
        };
        if *seen == modified {
            return;
        }
        if let Ok(reloaded) = load_config_from(Some(path))
            && let Ok(mut config) = self.config.write()
        {
            *config = reloaded;
            *seen = modified;
        }
    }

    /// Records that the daemon itself just wrote the config file.
    fn note_config_written(&self) {
        if let Ok(mut seen) = self.config_mtime.lock() {
            *seen = config_modified(self.config_path.as_deref());
        }
    }

    /// A snapshot of the current config; handlers work on the snapshot so no
    /// lock is held across an await.
    fn config(&self) -> Config {
        self.reload_config_if_changed();
        let mut config = self
            .config
            .read()
            .map(|config| config.clone())
            .unwrap_or_default();
        // npackd-user runs as one person and serves that person's own prefix
        // (`~/.local`). Without this it would fall back to the system store,
        // which a normal user cannot write, unless their config said
        // `[install].user = true`.
        if self.role == DaemonRole::User {
            config.install.user = true;
        }
        config
    }

    /// Registers a new transaction and spawns `make_work` (given a fresh
    /// `TransactionControl`) to run in the background, recording its outcome
    /// once it completes. Returns the transaction id immediately.
    fn start_transaction<F, Fut>(self: &Arc<Self>, make_work: F) -> u64
    where
        F: FnOnce(Arc<TransactionControl>) -> Fut,
        Fut: Future<Output = Result<serde_json::Value>> + Send + 'static,
    {
        let id = self.next_transaction_id.fetch_add(1, Ordering::Relaxed);
        let control = TransactionControl::new();
        self.transactions.lock().unwrap().insert(
            id,
            TransactionEntry {
                status: TransactionStatus::Running,
                control: control.clone(),
            },
        );
        let work = make_work(control);
        let state = self.clone();
        tokio::spawn(async move {
            let status = match work.await {
                Ok(result) => TransactionStatus::Succeeded { result },
                Err(error) if is_cancellation_error(&error) => TransactionStatus::Cancelled,
                Err(error) => TransactionStatus::Failed {
                    error_code: daemon_error_code(&error.to_string()),
                    error: error.to_string(),
                },
            };
            if let Ok(mut transactions) = state.transactions.lock()
                && let Some(entry) = transactions.get_mut(&id)
            {
                entry.status = status;
            }
        });
        id
    }
}

fn is_cancellation_error(error: &anyhow::Error) -> bool {
    matches!(
        error.to_string().as_str(),
        "installation cancelled" | "update cancelled"
    )
}

async fn run_daemon(
    socket: Option<PathBuf>,
    config: Config,
    role: DaemonRole,
    web: bool,
    web_port: u16,
) -> Result<()> {
    if web && role == DaemonRole::System {
        bail!("the web store is available only from the per-user daemon");
    }
    let web_listener = if web {
        Some(
            tokio::net::TcpListener::bind(std::net::SocketAddr::from((
                std::net::Ipv4Addr::LOCALHOST,
                web_port,
            )))
            .await
            .with_context(|| format!("binding web store to 127.0.0.1:{web_port}"))?,
        )
    } else {
        None
    };
    // Keep a web-enabled instance beside (rather than replacing) the normal
    // user daemon. Both instances use the same package store and its existing
    // transaction lock, so the web endpoint can run alongside the desktop GUI.
    let socket_path = if web && role == DaemonRole::User && socket.is_none() {
        dirs::runtime_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("npackd-web.sock")
    } else {
        daemon_socket_path(socket, role)
    };
    if let Some(parent) = socket_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    if web && socket_path.exists() && tokio::net::UnixStream::connect(&socket_path).await.is_ok() {
        bail!(
            "a web-enabled npackd is already listening at {}",
            socket_path.display()
        );
    }
    if socket_path.exists() {
        fs::remove_file(&socket_path)
            .with_context(|| format!("removing stale socket {}", socket_path.display()))?;
    }
    let listener = tokio::net::UnixListener::bind(&socket_path)
        .with_context(|| format!("binding {}", socket_path.display()))?;
    if role == DaemonRole::System {
        // Authorization is enforced per-request via PolicyKit below, not by
        // restricting who can connect to the socket -- matching how the
        // system D-Bus and other system daemons (e.g. PackageKit) work.
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o666))
            .with_context(|| format!("setting permissions on {}", socket_path.display()))?;
    }
    eprintln!("npackd listening on {}", socket_path.display());
    let state = Arc::new(DaemonState::new(config, role));
    if let Some(listener) = web_listener {
        let address = listener.local_addr()?;
        let token = Keys::generate().secret_key().to_secret_hex();
        eprintln!("npack web store: http://{address}/#token={token}");
        let web_state = state.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) if peer.ip().is_loopback() => {
                        let state = web_state.clone();
                        let token = token.clone();
                        tokio::spawn(async move {
                            if let Err(error) =
                                handle_web_connection(stream, address, &token, &state).await
                            {
                                eprintln!("npack web request error: {error:#}");
                            }
                        });
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("npack web listener error: {error}"),
                }
            }
        });
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let peer = stream.peer_cred().ok();
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_daemon_connection(stream, &state, peer).await {
                eprintln!("npackd connection error: {error:#}");
            }
        });
    }
}

/// Serves the bundled MkStack UI and a same-origin, authenticated bridge to
/// the user daemon. The loopback listener is intentionally unavailable from
/// the system daemon because HTTP requests do not carry Unix peer credentials
/// for PolicyKit authorization.
async fn handle_web_connection(
    stream: tokio::net::TcpStream,
    address: std::net::SocketAddr,
    token: &str,
    state: &Arc<DaemonState>,
) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    let mut reader = tokio::io::BufReader::new(stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    if request_line.len() > 8 * 1024 {
        bail!("HTTP request line is too large");
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default()
        .to_owned();
    if parts.next() != Some("HTTP/1.1")
        || parts.next().is_some()
        || method.is_empty()
        || path.is_empty()
    {
        bail!("invalid HTTP request line");
    }
    let mut headers = HashMap::new();
    let mut header_bytes = request_line.len();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            bail!("incomplete HTTP headers");
        }
        header_bytes += read;
        if header_bytes > 32 * 1024 {
            bail!("HTTP headers are too large");
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            bail!("invalid HTTP header");
        };
        if headers
            .insert(name.trim().to_ascii_lowercase(), value.trim().to_owned())
            .is_some()
        {
            bail!("duplicate HTTP header");
        }
    }
    if headers.contains_key("transfer-encoding") {
        bail!("chunked HTTP requests are not supported");
    }
    let host = format!("{address}");
    if headers.get("host").map(String::as_str) != Some(host.as_str()) {
        return write_web_response(
            reader.into_inner(),
            403,
            "text/plain; charset=utf-8",
            b"Invalid host",
        )
        .await;
    }
    if let Some(origin) = headers.get("origin")
        && origin != &format!("http://{host}")
    {
        return write_web_response(
            reader.into_inner(),
            403,
            "text/plain; charset=utf-8",
            b"Invalid origin",
        )
        .await;
    }
    if path.starts_with("/api/") {
        if method != "POST" {
            return write_web_response(
                reader.into_inner(),
                405,
                "application/json",
                b"{\"error\":\"POST required\"}",
            )
            .await;
        }
        let expected = format!("Bearer {token}");
        if headers.get("authorization") != Some(&expected) {
            return write_web_response(
                reader.into_inner(),
                401,
                "application/json",
                b"{\"error\":\"A valid local session token is required.\"}",
            )
            .await;
        }
    }
    let upload_route = path == "/api/local/inspect";
    let max_body = if upload_route {
        256 * 1024 * 1024
    } else {
        4 * 1024 * 1024
    };
    let body_length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()
        .context("invalid Content-Length")?
        .unwrap_or(0);
    if body_length > max_body {
        return write_web_response(
            reader.into_inner(),
            413,
            "application/json",
            b"{\"error\":\"Request body is too large.\"}",
        )
        .await;
    }
    let mut body = vec![0; body_length];
    reader.read_exact(&mut body).await?;
    let stream = reader.into_inner();

    if method == "GET" && path == "/" {
        let html = include_str!("../../npack-web/dist/index.html");
        return write_web_response(stream, 200, "text/html; charset=utf-8", html.as_bytes()).await;
    }
    if method == "GET" && path == "/assets/app.js" {
        return write_web_response(
            stream,
            200,
            "text/javascript; charset=utf-8",
            include_bytes!("../../npack-web/dist/assets/app.js"),
        )
        .await;
    }
    if method == "GET" && path == "/assets/app.css" {
        return write_web_response(
            stream,
            200,
            "text/css; charset=utf-8",
            include_bytes!("../../npack-web/dist/assets/app.css"),
        )
        .await;
    }
    if method == "GET" && path == "/favicon.ico" {
        return write_web_response(stream, 204, "image/x-icon", b"").await;
    }
    if !path.starts_with("/api/") {
        return write_web_response(stream, 404, "text/plain; charset=utf-8", b"Not found").await;
    }
    if upload_route {
        if body.is_empty() {
            return write_web_response(
                stream,
                400,
                "application/json",
                b"{\"error\":\"The .npk file is empty.\"}",
            )
            .await;
        }
        let filename = headers
            .get("x-npack-filename")
            .map(String::as_str)
            .unwrap_or("package.npk");
        if !filename.to_ascii_lowercase().ends_with(".npk") {
            return write_web_response(
                stream,
                400,
                "application/json",
                b"{\"error\":\"Choose a .npk package file.\"}",
            )
            .await;
        }
        let upload_id = Keys::generate().secret_key().to_secret_hex();
        let file_path = std::env::temp_dir().join(format!(
            "npack-web-upload-{}-{upload_id}.npk",
            std::process::id()
        ));
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file_path)
            .await?;
        if let Err(error) = file.write_all(&body).await {
            drop(file);
            let _ = tokio::fs::remove_file(&file_path).await;
            return Err(error.into());
        }
        if let Err(error) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(&file_path).await;
            return Err(error.into());
        }
        drop(file);
        let result = dispatch_daemon_request(
            state,
            DaemonRequest {
                id: 1,
                method: "InspectLocal".to_owned(),
                params: serde_json::json!({"path": file_path.clone()}),
            },
            None,
        )
        .await;
        match result {
            Ok(mut preview) => {
                if let Some(object) = preview.as_object_mut() {
                    object.remove("path");
                    object.insert("upload_id".into(), upload_id.clone().into());
                    object.insert("file_name".into(), filename.into());
                }
                state
                    .web_uploads
                    .lock()
                    .unwrap()
                    .insert(upload_id, file_path);
                let json = serde_json::to_vec(&serde_json::json!({"preview": preview}))?;
                return write_web_response(stream, 200, "application/json", &json).await;
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(file_path).await;
                let json = serde_json::to_vec(&serde_json::json!({"error": format!("{error:#}")}))?;
                return write_web_response(stream, 400, "application/json", &json).await;
            }
        }
    }
    if path == "/api/local/discard" {
        let request: serde_json::Value =
            serde_json::from_slice(&body).context("invalid upload-discard request")?;
        let upload_id = request
            .get("upload_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let already_installing = state.web_uploads_in_use.lock().unwrap().contains(upload_id);
        if already_installing {
            return write_web_response(
                stream,
                409,
                "application/json",
                b"{\"error\":\"This upload is already being installed.\"}",
            )
            .await;
        }
        let file_path = state.web_uploads.lock().unwrap().remove(upload_id);
        if let Some(file_path) = file_path {
            let _ = tokio::fs::remove_file(file_path).await;
        }
        return write_web_response(stream, 200, "application/json", b"{\"discarded\":true}").await;
    }
    if path == "/api/local/install" {
        let request: serde_json::Value =
            serde_json::from_slice(&body).context("invalid upload-install request")?;
        let upload_id = request
            .get("upload_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let reserved = state
            .web_uploads_in_use
            .lock()
            .unwrap()
            .insert(upload_id.to_owned());
        if !reserved {
            return write_web_response(
                stream,
                409,
                "application/json",
                b"{\"error\":\"This upload is already being installed.\"}",
            )
            .await;
        }
        let file_path = state.web_uploads.lock().unwrap().get(upload_id).cloned();
        let Some(file_path) = file_path else {
            state.web_uploads_in_use.lock().unwrap().remove(upload_id);
            return write_web_response(
                stream,
                404,
                "application/json",
                b"{\"error\":\"This upload has expired. Select the file again.\"}",
            )
            .await;
        };
        let capabilities = request
            .get("allow_capability")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        let result = dispatch_daemon_request(state, DaemonRequest {
            id: 1,
            method: "InstallLocal".to_owned(),
            params: serde_json::json!({"path": file_path, "allow_capability": capabilities, "async": true}),
        }, None).await;
        let json =
            match result {
                Ok(value) => {
                    if let Some(transaction_id) = value
                        .get("transaction_id")
                        .and_then(serde_json::Value::as_u64)
                    {
                        let state = state.clone();
                        let upload_id = upload_id.to_owned();
                        tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                let status = dispatch_daemon_request(&state, DaemonRequest {
                                id: 1,
                                method: "GetTransaction".to_owned(),
                                params: serde_json::json!({"transaction_id": transaction_id}),
                            }, None).await;
                                let status = status.ok().and_then(|value| {
                                    value
                                        .get("status")
                                        .and_then(serde_json::Value::as_str)
                                        .map(str::to_owned)
                                });
                                if status.as_deref().is_some_and(|status| status != "running") {
                                    if let Ok(mut in_use) = state.web_uploads_in_use.lock() {
                                        in_use.remove(&upload_id);
                                    }
                                    if matches!(status.as_deref(), Some("succeeded" | "cancelled"))
                                    {
                                        let path = state
                                            .web_uploads
                                            .lock()
                                            .ok()
                                            .and_then(|mut uploads| uploads.remove(&upload_id));
                                        if let Some(path) = path {
                                            let _ = tokio::fs::remove_file(path).await;
                                        }
                                    }
                                    break;
                                }
                            }
                        });
                    } else if let Ok(mut in_use) = state.web_uploads_in_use.lock() {
                        in_use.remove(upload_id);
                    }
                    serde_json::to_vec(&serde_json::json!({"result": value}))?
                }
                Err(error) => {
                    state.web_uploads_in_use.lock().unwrap().remove(upload_id);
                    serde_json::to_vec(&serde_json::json!({"error": format!("{error:#}")}))?
                }
            };
        return write_web_response(stream, 200, "application/json", &json).await;
    }

    let request: DaemonRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            let json = serde_json::to_vec(
                &serde_json::json!({"error": format!("invalid request: {error}")}),
            )?;
            return write_web_response(stream, 400, "application/json", &json).await;
        }
    };
    if matches!(request.method.as_str(), "InspectLocal" | "InstallLocal") {
        return write_web_response(
            stream,
            403,
            "application/json",
            b"{\"error\":\"Use the local package upload flow.\"}",
        )
        .await;
    }
    let id = request.id;
    let response = match dispatch_daemon_request(state, request, None).await {
        Ok(result) => DaemonResponse {
            id,
            result: Some(result),
            error: None,
            error_code: None,
        },
        Err(error) => {
            let message = format!("{error:#}");
            DaemonResponse {
                id,
                result: None,
                error_code: Some(daemon_error_code(&message)),
                error: Some(message),
            }
        }
    };
    let json = serde_json::to_vec(&response)?;
    write_web_response(stream, 200, "application/json", &json).await
}

async fn write_web_response(
    mut stream: tokio::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let status_text = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len(),
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await?;
    Ok(())
}

async fn handle_daemon_connection(
    stream: tokio::net::UnixStream,
    state: &Arc<DaemonState>,
    peer: Option<tokio::net::unix::UCred>,
) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (reader, mut writer) = stream.into_split();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<DaemonRequest>(&line) {
            Ok(request) => {
                let id = request.id;
                match dispatch_daemon_request(state, request, peer.as_ref()).await {
                    Ok(result) => DaemonResponse::ok(id, result),
                    Err(error) => DaemonResponse::err(id, error),
                }
            }
            Err(error) => DaemonResponse {
                id: 0,
                result: None,
                error: Some(format!("invalid request: {error}")),
                error_code: Some("invalid_request"),
            },
        };
        let mut serialized = serde_json::to_string(&response)?;
        serialized.push('\n');
        writer.write_all(serialized.as_bytes()).await?;
        writer.flush().await?;
    }
    Ok(())
}

async fn dispatch_daemon_request(
    state: &Arc<DaemonState>,
    request: DaemonRequest,
    peer: Option<&tokio::net::unix::UCred>,
) -> Result<serde_json::Value> {
    // Refuse before asking anyone for an administrator password for something
    // this service will not do.
    if matches!(request.method.as_str(), "InspectLocal" | "InstallLocal") {
        require_user_daemon(state)?;
    }
    match peer {
        Some(peer) => {
            if let Some(action_id) = required_authorization(state.role, peer.uid(), &request.method)
            {
                authorize_system_action(action_id, peer.pid().map(|pid| pid as u32)).await?;
            }
        }
        // No peer credentials (e.g. `peer_cred()` failed): fail closed for
        // anything the system daemon would otherwise gate, rather than
        // silently treating an unidentifiable peer as authorized.
        None if state.role == DaemonRole::System
            && polkit_action_for_method(&request.method).is_some() =>
        {
            bail!("cannot authorize request: no peer credentials available");
        }
        None => {}
    }
    match request.method.as_str() {
        "Search" => daemon_search(&state.config(), request.params).await,
        "GetPackage" => daemon_get_package(&state.config(), request.params).await,
        "ListInstalled" => daemon_list_installed(&state.config(), request.params),
        "Install" => daemon_install(state, request.params).await,
        "InspectLocal" => daemon_inspect_local(state, request.params).await,
        "InstallLocal" => daemon_install_local(state, request.params).await,
        "Remove" => daemon_remove(&state.config(), request.params),
        "Update" => daemon_update(state, request.params).await,
        "CheckUpdates" => daemon_check_updates(&state.config(), request.params).await,
        "GetConfig" => daemon_get_config(state),
        "ListTrustedPublishers" => daemon_list_trusted_publishers(state),
        "GetIcon" => daemon_get_icon(request.params).await,
        "RunDoctor" => daemon_run_doctor(state, request.params).await,
        "ListCategories" => daemon_list_categories(&state.config(), request.params).await,
        "CatalogueStatus" => daemon_catalogue_status(request.params),
        "RefreshCatalogue" => daemon_refresh_catalogue(state, request.params).await,
        "GetHistory" => daemon_get_history(&state.config(), request.params),
        "ListRollbacks" => daemon_list_rollbacks(&state.config(), request.params),
        "Rollback" => daemon_rollback(&state.config(), request.params),
        "ResolvePublisher" => daemon_resolve_publisher(state, request.params).await,
        "GetPublisherProfiles" => daemon_get_publisher_profiles(state, request.params).await,
        "AddTrustedPublisher" => daemon_add_trusted_publisher(state, request.params).await,
        "RemoveTrustedPublisher" => daemon_remove_trusted_publisher(state, request.params),
        "SaveConfig" => daemon_save_config(state, request.params),
        "GetTransaction" => daemon_get_transaction(state, request.params),
        "CancelTransaction" => daemon_cancel_transaction(state, request.params),
        other => bail!("unknown method {other}"),
    }
}

/// Whether `publisher` (hex or npub) is in the configured trust list. This is
/// the daemon-side notion shown to GUIs as `"trust": "trusted" | "unknown"`:
/// with an empty list nobody is "trusted" yet, even though the CLI's filter
/// treats an empty list as "accept any publisher".
fn trust_status(config: &Config, publisher: &str) -> &'static str {
    let hex = normalize_publisher_reference(publisher);
    let trusted = config
        .trust
        .publishers
        .iter()
        .any(|entry| normalize_publisher_reference(entry) == hex);
    if trusted { "trusted" } else { "unknown" }
}

fn publisher_json(entry: &str) -> serde_json::Value {
    serde_json::json!({
        "publisher": normalize_publisher_reference(entry),
        "npub": display_publisher(entry),
    })
}

fn daemon_get_config(state: &Arc<DaemonState>) -> Result<serde_json::Value> {
    let config = state.config();
    Ok(serde_json::json!({
        "first_run": config.first_run,
        "config_path": state.config_path,
        "relays": config.network.relays,
        "blossom": config.storage.blossom,
        "relays_defaulted": config.relays_defaulted,
        "blossom_defaulted": config.blossom_defaulted,
        "allow_post_install_from_trusted": config.install.allow_post_install_from_trusted,
        "trusted_publishers": config.trust.publishers.iter().map(|p| publisher_json(p)).collect::<Vec<_>>(),
    }))
}

fn daemon_list_trusted_publishers(state: &Arc<DaemonState>) -> Result<serde_json::Value> {
    let config = state.config();
    Ok(serde_json::Value::Array(
        config
            .trust
            .publishers
            .iter()
            .map(|publisher| publisher_json(publisher))
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
struct PublisherParams {
    publisher: String,
}

fn config_write_path(state: &DaemonState) -> Result<&Path> {
    state
        .config_path
        .as_deref()
        .context("no config directory available to save settings")
}

async fn daemon_add_trusted_publisher(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: PublisherParams =
        serde_json::from_value(params).context("invalid AddTrustedPublisher params")?;
    let (hex, name) = resolve_publisher_input(&params.publisher).await?;
    let path = config_write_path(state)?;
    state.reload_config_if_changed();
    let mut config = state
        .config
        .write()
        .map_err(|_| anyhow!("config lock poisoned"))?;
    if let Some(publishers) = trust_list_with(&config.trust.publishers, &hex) {
        persist_trust_list(path, &publishers)?;
        config.trust.publishers = publishers;
    }
    config.first_run = false;
    state.note_config_written();
    let mut value = publisher_json(&hex);
    if let (Some(name), Some(object)) = (name, value.as_object_mut()) {
        object.insert("nip05".into(), name.display().into());
        object.insert("label".into(), name.display().into());
    }
    Ok(value)
}

fn daemon_remove_trusted_publisher(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: PublisherParams =
        serde_json::from_value(params).context("invalid RemoveTrustedPublisher params")?;
    let hex = normalize_publisher_reference(params.publisher.trim());
    let path = config_write_path(state)?;
    state.reload_config_if_changed();
    let mut config = state
        .config
        .write()
        .map_err(|_| anyhow!("config lock poisoned"))?;
    let removed = match trust_list_without(&config.trust.publishers, &hex) {
        Some(publishers) => {
            persist_trust_list(path, &publishers)?;
            config.trust.publishers = publishers;
            true
        }
        None => false,
    };
    drop(config);
    state.note_config_written();
    Ok(serde_json::json!({ "removed": removed, "publisher": hex }))
}

#[derive(Debug, Deserialize, Default)]
struct SaveConfigParams {
    #[serde(default)]
    relays: Option<Vec<String>>,
    #[serde(default)]
    blossom: Option<Vec<String>>,
    #[serde(default)]
    allow_post_install_from_trusted: Option<bool>,
}

fn clean_endpoints(values: Vec<String>, schemes: &[&str], what: &str) -> Result<Vec<String>> {
    let mut cleaned = Vec::new();
    for value in values {
        let value = value.trim().trim_end_matches('/').to_owned();
        if value.is_empty() {
            continue;
        }
        if !schemes.iter().any(|scheme| value.starts_with(scheme)) {
            bail!(
                "invalid {what} {value}: expected a URL starting with {}",
                schemes.join(" or ")
            );
        }
        if !cleaned.contains(&value) {
            cleaned.push(value);
        }
    }
    Ok(cleaned)
}

/// Writes the relays / Blossom servers to `config.toml` (the effective ones
/// when a field is omitted, which is how a first-run "use recommended
/// settings" persists the built-in defaults). An explicitly empty list reverts
/// that setting to the built-in defaults.
fn daemon_save_config(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: SaveConfigParams =
        serde_json::from_value(params).context("invalid SaveConfig params")?;
    let path = config_write_path(state)?;
    state.reload_config_if_changed();
    let mut config = state
        .config
        .write()
        .map_err(|_| anyhow!("config lock poisoned"))?;
    let mut updated = config.clone();
    if let Some(relays) = params.relays {
        updated.network.relays = clean_endpoints(relays, &["ws://", "wss://"], "relay")?;
        updated.relays_defaulted = false;
    }
    if let Some(blossom) = params.blossom {
        updated.storage.blossom =
            clean_endpoints(blossom, &["http://", "https://"], "Blossom server")?;
        updated.blossom_defaulted = false;
    }
    if let Some(allow) = params.allow_post_install_from_trusted {
        updated.install.allow_post_install_from_trusted = allow;
    }
    let (relays, blossom) = (
        updated.network.relays.clone(),
        updated.storage.blossom.clone(),
    );
    let allow_post_install_from_trusted = updated.install.allow_post_install_from_trusted;
    update_config_file(path, |table| {
        // Only persist non-empty lists; an empty list means "use defaults".
        if !relays.is_empty() {
            config_section(table, "network").insert("relays".into(), string_array(&relays));
        } else {
            config_section(table, "network").remove("relays");
        }
        if !blossom.is_empty() {
            config_section(table, "storage").insert("blossom".into(), string_array(&blossom));
        } else {
            config_section(table, "storage").remove("blossom");
        }
        let install = config_section(table, "install");
        if allow_post_install_from_trusted {
            install.insert(
                "allow_post_install_from_trusted".into(),
                toml::Value::Boolean(true),
            );
        } else {
            install.remove("allow_post_install_from_trusted");
        }
    })?;
    updated.first_run = false;
    updated.apply_defaults();
    *config = updated;
    drop(config);
    state.note_config_written();
    daemon_get_config(state)
}

// ---------------------------------------------------------------------------
// Trust list editing, shared by `npack trust` and the daemon
// ---------------------------------------------------------------------------

/// `list` plus `hex` (stored as an npub, which is what people recognise), or
/// `None` when that publisher is already in the list.
fn trust_list_with(list: &[String], hex: &str) -> Option<Vec<String>> {
    if list
        .iter()
        .any(|entry| normalize_publisher_reference(entry) == hex)
    {
        return None;
    }
    let mut updated = list.to_vec();
    updated.push(display_publisher(hex));
    Some(updated)
}

/// `list` without `hex`, or `None` when it was not in the list.
fn trust_list_without(list: &[String], hex: &str) -> Option<Vec<String>> {
    let updated: Vec<String> = list
        .iter()
        .filter(|entry| normalize_publisher_reference(entry) != hex)
        .cloned()
        .collect();
    (updated.len() != list.len()).then_some(updated)
}

fn persist_trust_list(path: &Path, publishers: &[String]) -> Result<()> {
    update_config_file(path, |table| {
        config_section(table, "trust").insert("publishers".into(), string_array(publishers));
    })
}

/// The trust list as stored on disk (an absent file means no one is trusted).
fn trusted_publishers_at(path: &Path) -> Result<Vec<String>> {
    Ok(load_config_from(Some(path))?.trust.publishers)
}

/// Whether to go ahead: `--yes` always does; otherwise the user must answer
/// at a terminal. Piped or scripted input never counts as consent.
fn confirmation_decision(
    yes: bool,
    interactive: bool,
    answer: impl FnOnce() -> io::Result<String>,
) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !interactive {
        bail!("refusing to change the trust list without confirmation; pass --yes to confirm");
    }
    Ok(matches!(
        answer()?.trim().to_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn ask_on_terminal(question: &str) -> io::Result<String> {
    eprint!("{question} ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer)
}

fn print_identity(identity: &PublisherIdentity) {
    println!("  key       {}", identity.npub);
    if let Some(label) = &identity.label {
        println!("  name      {label} ({})", green("verified by its domain"));
    } else {
        if let Some(nip05) = &identity.nip05 {
            println!(
                "  claims    {nip05} ({})",
                yellow("unverified: its domain does not confirm this key")
            );
        }
        if let Some(name) = &identity.claimed_name {
            println!("  profile   \"{name}\" ({})", yellow("self-reported"));
        }
    }
}

async fn trust_command(action: TrustAction, config: &Config) -> Result<()> {
    let path = config_file_path().context("no config directory available")?;
    match action {
        TrustAction::Add {
            publisher,
            yes,
            relay,
        } => {
            let (hex, name) = resolve_publisher_input(&publisher).await?;
            let mut identity = PublisherIdentity::bare(&hex);
            if let Some(name) = &name {
                // The domain vouched for this key just now.
                identity.label = Some(name.display());
                identity.nip05 = Some(name.display());
                identity.nip05_verified = true;
            } else {
                let relays = normalize_relays(relay, config);
                eprintln!("Looking up profile...");
                if let Ok(found) = lookup_identities(&relays, &[PublicKey::from_hex(&hex)?]).await
                    && let Some(found) = found.into_iter().next()
                {
                    identity = found;
                }
            }
            if trusted_publishers_at(&path)?
                .iter()
                .any(|entry| normalize_publisher_reference(entry) == hex)
            {
                println!("Already trusted: {}", identity.npub);
                return Ok(());
            }
            println!("Trust this publisher?");
            print_identity(&identity);
            if !confirmation_decision(yes, io::stdin().is_terminal(), || {
                ask_on_terminal("Trust them? [y/N]")
            })? {
                println!("Not trusted.");
                return Ok(());
            }
            if let Some(updated) = trust_list_with(&trusted_publishers_at(&path)?, &hex) {
                persist_trust_list(&path, &updated)?;
            }
            println!("{} {}", green("trusted"), identity.npub);
        }
        TrustAction::Remove { publisher } => {
            let (hex, _) = resolve_publisher_input(&publisher).await.map_err(|error| {
                anyhow!("{error:#}\nuse `npack trust list` to find the publisher's npub")
            })?;
            let Some(updated) = trust_list_without(&trusted_publishers_at(&path)?, &hex) else {
                bail!(
                    "{} is not in the trusted publisher list",
                    display_publisher(&hex)
                );
            };
            persist_trust_list(&path, &updated)?;
            println!(
                "{} {}",
                yellow("no longer trusted"),
                display_publisher(&hex)
            );
        }
        TrustAction::List { names, relay } => {
            let publishers = trusted_publishers_at(&path)?;
            if publishers.is_empty() {
                println!("No trusted publishers. Any publisher is accepted until you add one.");
                return Ok(());
            }
            let keys = publishers
                .iter()
                .map(|entry| {
                    PublicKey::parse(entry)
                        .with_context(|| format!("invalid trusted publisher key: {entry}"))
                })
                .collect::<Result<Vec<_>>>()?;
            let identities = if names {
                let relays = normalize_relays(relay, config);
                eprintln!("Looking up names...");
                lookup_identities(&relays, &keys).await?
            } else {
                keys.iter()
                    .map(|key| PublisherIdentity::bare(&key.to_hex()))
                    .collect()
            };
            for identity in identities {
                match (&identity.label, names) {
                    (Some(label), _) => println!("{}  {label}", identity.npub),
                    (None, true) => println!("{}  (no verified name)", identity.npub),
                    (None, false) => println!("{}", identity.npub),
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Store icons
//
// A release's icon is a stand-alone Blossom blob whose SHA-256 the publisher
// signed. The daemon fetches it on behalf of a GUI, but only the URL from a
// release already in its own catalogue, never one a caller supplies, so it is
// not a general "fetch this URL" service. Fetches are HTTPS to a public domain
// name, follow no redirects, are size-capped, must match the signed hash and
// must look like a PNG or SVG. Verified icons are cached by hash.
// ---------------------------------------------------------------------------

/// Downloads and checks an icon. `secure` is the production setting (https to
/// a public DNS name); tests turn it off to talk to a loopback server.
async fn fetch_icon_bytes(icon: &IconBlob, secure: bool) -> Result<Vec<u8>> {
    let url = Url::parse(&icon.url).context("icon URL is not valid")?;
    if secure {
        let public_domain = match url.host() {
            Some(url::Host::Domain(domain)) => is_public_dns_name(&domain.to_lowercase()),
            _ => false,
        };
        if url.scheme() != "https" || !public_domain || url.port().is_some() {
            bail!("icon URL must be https to a public domain name");
        }
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(NETWORK_TIMEOUT_SECS))
        .https_only(secure)
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .context("could not reach the icon server")?;
    if !response.status().is_success() {
        bail!(
            "the icon server answered HTTP {}",
            response.status().as_u16()
        );
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.context("reading the icon")? {
        if bytes.len() + chunk.len() > MAX_ICON_BYTES {
            bail!("the icon is larger than {MAX_ICON_BYTES} bytes");
        }
        bytes.extend_from_slice(&chunk);
    }
    verify_icon_bytes(&bytes, &icon.sha256)?;
    Ok(bytes)
}

/// The signed hash must match and the bytes must really be a PNG or SVG.
fn verify_icon_bytes(bytes: &[u8], sha256: &str) -> Result<&'static str> {
    if hex::encode(Sha256::digest(bytes)) != sha256.to_ascii_lowercase() {
        bail!("icon does not match its signed SHA-256");
    }
    icon_media_type(bytes)
}

#[derive(Debug, Deserialize)]
struct GetIconParams {
    release_event_id: String,
    #[serde(default)]
    store: Option<PathBuf>,
}

async fn daemon_get_icon(params: serde_json::Value) -> Result<serde_json::Value> {
    let params: GetIconParams = serde_json::from_value(params).context("invalid GetIcon params")?;
    let root = params.store.unwrap_or_else(default_store);
    get_icon_at(&root, &params.release_event_id, true).await
}

async fn get_icon_at(
    root: &Path,
    release_event_id: &str,
    secure: bool,
) -> Result<serde_json::Value> {
    use base64::Engine;
    let catalogue =
        load_catalogue(root)?.context("no local catalogue found; run `npack refresh` first")?;
    let event = catalogue
        .releases
        .iter()
        .find(|event| event.id.to_hex() == release_event_id)
        .filter(|event| event.verify().is_ok() && release_event_is_v1(event))
        .with_context(|| {
            format!("no release named {release_event_id} found in the local catalogue; try `npack refresh`")
        })?;
    let icon = app_metadata_from_event(event)
        .icon_blob
        .context("this release has no store icon")?;
    let sha256 = icon.sha256.to_ascii_lowercase();
    let cached = root.join("icons").join(&sha256);
    // A cached file is trusted only after its hash is checked again.
    let cached_bytes = fs::read(&cached)
        .ok()
        .filter(|bytes| verify_icon_bytes(bytes, &sha256).is_ok());
    let bytes = match cached_bytes {
        Some(bytes) => bytes,
        None => {
            let bytes = fetch_icon_bytes(&icon, secure).await?;
            if let Some(parent) = cached.parent() {
                fs::create_dir_all(parent)?;
            }
            let temporary = cached.with_extension("tmp");
            fs::write(&temporary, &bytes)?;
            fs::rename(&temporary, &cached)?;
            bytes
        }
    };
    let media_type = icon_media_type(&bytes)?;
    Ok(serde_json::json!({
        "sha256": sha256,
        "media_type": media_type,
        "data": base64::engine::general_purpose::STANDARD.encode(&bytes),
    }))
}

// ---------------------------------------------------------------------------
// Publisher names (NIP-05)
//
// A publisher is a pubkey; a NIP-05 name (`alice@example.com`) is a readable
// pointer to one. Names are only ever a convenience: the key is what gets
// trusted and stored, a name is shown as verified only when its domain maps it
// back to the same key, and a self-reported profile name is always labelled as
// unverified because anyone can claim any name.
// ---------------------------------------------------------------------------

const NIP05_MAX_BYTES: usize = 64 * 1024;
const NIP05_TIMEOUT_SECS: u64 = 10;
const IDENTITY_CACHE_SECS: u64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Nip05Identifier {
    name: String,
    domain: String,
}

impl Nip05Identifier {
    /// `_@domain` is displayed as just `domain`, per NIP-05.
    fn display(&self) -> String {
        if self.name == "_" {
            self.domain.clone()
        } else {
            format!("{}@{}", self.name, self.domain)
        }
    }
}

/// Parses `name@domain` (or a bare `domain`, meaning `_@domain`). Returns
/// `None` for anything that is not a plausible public NIP-05 identifier --
/// including IP literals, ports, and local-only domains, which the daemon
/// refuses to query.
fn parse_nip05(input: &str) -> Option<Nip05Identifier> {
    let input = input.trim().to_lowercase();
    let (name, domain) = input.split_once('@').unwrap_or(("_", input.as_str()));
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        || !is_public_dns_name(domain)
    {
        return None;
    }
    Some(Nip05Identifier {
        name: name.to_owned(),
        domain: domain.to_owned(),
    })
}

fn is_public_dns_name(domain: &str) -> bool {
    if domain.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let well_formed = labels.iter().all(|label| {
        (1..=63).contains(&label.len())
            && label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    });
    let tld = labels[labels.len() - 1];
    // An all-numeric last label is an IPv4 address, not a name.
    well_formed
        && !tld.chars().all(|c| c.is_ascii_digit())
        && !matches!(
            tld,
            "local" | "localhost" | "internal" | "lan" | "home" | "corp"
        )
}

/// Looks `identifier` up under `base` (`https://domain` in production) and
/// returns the lowercase hex pubkey it maps to. Redirects are not followed
/// (NIP-05 forbids it), the body is size-capped, and with `https_only` a
/// plain-http `base` is refused.
async fn fetch_nip05_pubkey_at(
    base: &str,
    identifier: &Nip05Identifier,
    https_only: bool,
) -> Result<String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(NIP05_TIMEOUT_SECS))
        .https_only(https_only)
        .build()?;
    let mut response = client
        .get(format!("{base}/.well-known/nostr.json"))
        .query(&[("name", identifier.name.as_str())])
        .header("Accept", "application/json")
        .send()
        .await
        .context("could not reach the domain")?;
    if !response.status().is_success() {
        bail!("the domain answered HTTP {}", response.status().as_u16());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.context("reading the response")? {
        if body.len() + chunk.len() > NIP05_MAX_BYTES {
            bail!("the response was larger than {NIP05_MAX_BYTES} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    let document: serde_json::Value =
        serde_json::from_slice(&body).context("the response was not valid JSON")?;
    let key = document
        .get("names")
        .and_then(|names| names.get(&identifier.name))
        .and_then(serde_json::Value::as_str)
        .with_context(|| format!("the domain has no entry for {}", identifier.name))?;
    // NIP-05 specifies hex keys; npub here would be a spec violation.
    if key.len() != 64 {
        bail!("the domain returned a key that is not 64-character hex");
    }
    Ok(PublicKey::from_hex(key)
        .context("the domain returned an invalid public key")?
        .to_hex())
}

async fn resolve_nip05(identifier: &Nip05Identifier) -> Result<String> {
    fetch_nip05_pubkey_at(&format!("https://{}", identifier.domain), identifier, true)
        .await
        .map_err(|error| {
            anyhow!(
                "NIP-05 lookup failed for {}: {error:#}",
                identifier.display()
            )
        })
}

/// Turns user input -- an npub, a hex key, or a NIP-05 name -- into a hex
/// pubkey, plus the verified name when the input was one.
async fn resolve_publisher_input(input: &str) -> Result<(String, Option<Nip05Identifier>)> {
    let input = input.trim();
    if let Ok(key) = PublicKey::parse(input) {
        return Ok((key.to_hex(), None));
    }
    match parse_nip05(input) {
        Some(identifier) => Ok((resolve_nip05(&identifier).await?, Some(identifier))),
        None => bail!("invalid publisher key: {input} (expected an npub, hex key or name@domain)"),
    }
}

/// Strips control and bidirectional-override characters from text a stranger
/// controls (profile names), and caps its length, before it is shown.
fn sanitize_display_text(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    let cleaned = cleaned.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

#[derive(Debug, Clone, Serialize)]
struct PublisherIdentity {
    publisher: String,
    npub: String,
    /// Set only when the publisher's claimed NIP-05 name was confirmed by its
    /// domain. This is the one name a frontend may present as verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// The NIP-05 name the profile claims, verified or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    nip05: Option<String>,
    nip05_verified: bool,
    /// Self-reported profile name. Unverified: anyone can claim any name.
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed_name: Option<String>,
}

impl PublisherIdentity {
    fn bare(hex: &str) -> Self {
        Self {
            publisher: hex.to_owned(),
            npub: display_publisher(hex),
            label: None,
            nip05: None,
            nip05_verified: false,
            claimed_name: None,
        }
    }
}

/// Fetches the newest signed kind-0 profile for each author from `relays`.
async fn fetch_profile_claims(
    relays: &[String],
    authors: &[PublicKey],
) -> Result<HashMap<String, serde_json::Value>> {
    if relays.is_empty() || authors.is_empty() {
        return Ok(HashMap::new());
    }
    let client = Client::default();
    for relay in relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    let events = client
        .fetch_events(
            Filter::new()
                .kind(Kind::Metadata)
                .authors(authors.iter().copied())
                .limit(authors.len() * 4),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await;
    client.disconnect().await;
    let mut newest: HashMap<String, (u64, serde_json::Value)> = HashMap::new();
    for event in events? {
        if event.verify().is_err() {
            continue;
        }
        let Ok(profile) = serde_json::from_str::<serde_json::Value>(&event.content) else {
            continue;
        };
        let created = event.created_at.as_secs();
        let author = event.pubkey.to_hex();
        if newest.get(&author).is_none_or(|(seen, _)| created > *seen) {
            newest.insert(author, (created, profile));
        }
    }
    Ok(newest
        .into_iter()
        .map(|(author, (_, profile))| (author, profile))
        .collect())
}

/// Builds a publisher's identity from its (unverified) profile claims,
/// confirming any claimed NIP-05 name against its domain.
async fn build_identity(hex: &str, claims: Option<&serde_json::Value>) -> PublisherIdentity {
    let mut identity = PublisherIdentity::bare(hex);
    let Some(claims) = claims else {
        return identity;
    };
    let text = |field: &str| {
        claims
            .get(field)
            .and_then(serde_json::Value::as_str)
            .and_then(sanitize_display_text)
    };
    identity.claimed_name = text("display_name").or_else(|| text("name"));
    if let Some(claimed) = claims
        .get("nip05")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_nip05)
    {
        identity.nip05 = Some(claimed.display());
        if resolve_nip05(&claimed)
            .await
            .is_ok_and(|resolved| resolved == hex)
        {
            identity.nip05_verified = true;
            identity.label = Some(claimed.display());
        }
    }
    identity
}

/// Looks up each key's identity: profile claims from `relays`, then each
/// claimed NIP-05 name confirmed against its domain. Fails if no relay could
/// be queried.
async fn lookup_identities(
    relays: &[String],
    keys: &[PublicKey],
) -> Result<Vec<PublisherIdentity>> {
    let claims = fetch_profile_claims(relays, keys).await?;
    Ok(build_identities(keys, &claims).await)
}

/// Like `lookup_identities`, but a relay failure yields bare identities and
/// `reached == false` instead of an error.
async fn lookup_identities_lenient(
    relays: &[String],
    keys: &[PublicKey],
) -> (Vec<PublisherIdentity>, bool) {
    let claims = fetch_profile_claims(relays, keys).await;
    let reached = claims.is_ok();
    let claims = claims.unwrap_or_default();
    (build_identities(keys, &claims).await, reached)
}

async fn build_identities(
    keys: &[PublicKey],
    claims: &HashMap<String, serde_json::Value>,
) -> Vec<PublisherIdentity> {
    futures_util::future::join_all(keys.iter().map(|key| {
        let hex = key.to_hex();
        let claim = claims.get(&hex);
        async move { build_identity(&hex, claim).await }
    }))
    .await
}

#[derive(Debug, Deserialize, Default)]
struct ProfilesParams {
    #[serde(default)]
    publishers: Vec<String>,
    #[serde(default)]
    relay: Vec<String>,
    /// Bypass the one-hour identity cache.
    #[serde(default)]
    refresh: bool,
}

/// Looks up readable identities for `publishers` (hex or npub), best effort:
/// a relay or domain that cannot be reached yields a bare identity rather
/// than an error, and such results are not cached so the next call retries.
async fn daemon_get_publisher_profiles(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: ProfilesParams =
        serde_json::from_value(params).context("invalid GetPublisherProfiles params")?;
    let config = state.config();
    let keys = params
        .publishers
        .iter()
        .map(|publisher| {
            PublicKey::parse(publisher.trim())
                .with_context(|| format!("invalid publisher key: {publisher}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let ttl = std::time::Duration::from_secs(IDENTITY_CACHE_SECS);
    let cached = |hex: &str| -> Option<PublisherIdentity> {
        if params.refresh {
            return None;
        }
        let cache = state.identities.lock().ok()?;
        let (stored, identity) = cache.get(hex)?;
        (stored.elapsed() < ttl).then(|| identity.clone())
    };
    let missing: Vec<PublicKey> = keys
        .iter()
        .filter(|key| cached(&key.to_hex()).is_none())
        .copied()
        .collect();
    let mut fresh: HashMap<String, PublisherIdentity> = HashMap::new();
    if !missing.is_empty() {
        let relays = normalize_relays(params.relay, &config);
        let (built, reached) = lookup_identities_lenient(&relays, &missing).await;
        for identity in built {
            if reached && let Ok(mut cache) = state.identities.lock() {
                cache.insert(
                    identity.publisher.clone(),
                    (std::time::Instant::now(), identity.clone()),
                );
            }
            fresh.insert(identity.publisher.clone(), identity);
        }
    }
    let identities: Vec<PublisherIdentity> = keys
        .iter()
        .map(|key| {
            let hex = key.to_hex();
            cached(&hex)
                .or_else(|| fresh.get(&hex).cloned())
                .unwrap_or_else(|| PublisherIdentity::bare(&hex))
        })
        .collect();
    Ok(serde_json::to_value(identities)?)
}

#[derive(Debug, Deserialize)]
struct ResolvePublisherParams {
    query: String,
    #[serde(default)]
    relay: Vec<String>,
}

/// Resolves what a user typed -- npub, hex key, or `name@domain` -- to one
/// publisher identity, so a frontend can show who it is before trusting them.
async fn daemon_resolve_publisher(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: ResolvePublisherParams =
        serde_json::from_value(params).context("invalid ResolvePublisher params")?;
    let (hex, name) = resolve_publisher_input(&params.query).await?;
    if let Some(name) = name {
        // The domain vouched for this key just now, so the name is verified.
        let mut identity = PublisherIdentity::bare(&hex);
        identity.nip05 = Some(name.display());
        identity.label = Some(name.display());
        identity.nip05_verified = true;
        return Ok(serde_json::to_value(identity)?);
    }
    let profiles = daemon_get_publisher_profiles(
        state,
        serde_json::json!({ "publishers": [hex], "relay": params.relay }),
    )
    .await?;
    Ok(profiles
        .as_array()
        .and_then(|items| items.first().cloned())
        .unwrap_or_else(|| serde_json::to_value(PublisherIdentity::bare(&hex)).unwrap_or_default()))
}

#[derive(Debug, Deserialize, Default)]
struct HistoryParams {
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
}

/// Newest-first change history, each entry with a display `reference`.
fn daemon_get_history(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: HistoryParams =
        serde_json::from_value(params).context("invalid GetHistory params")?;
    let root = install_paths(params.store.as_deref(), params.user || config.install.user).0;
    let filter = params
        .package
        .as_deref()
        .map(split_package_reference)
        .transpose()?;
    let entries: Vec<serde_json::Value> = load_history(&root)
        .into_iter()
        .rev()
        .filter(|entry| {
            filter.as_ref().is_none_or(|(publisher, name)| {
                &entry.publisher == publisher && &entry.name == name
            })
        })
        .take(params.limit.unwrap_or(100))
        .map(|entry| {
            let mut value = serde_json::to_value(&entry).unwrap_or_default();
            if let Some(object) = value.as_object_mut() {
                object.insert(
                    "reference".into(),
                    format!("{}/{}", display_publisher(&entry.publisher), entry.name).into(),
                );
            }
            value
        })
        .collect();
    Ok(serde_json::Value::Array(entries))
}

/// The installed packages that can be switched back right now, and to what.
fn daemon_list_rollbacks(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: HistoryParams =
        serde_json::from_value(params).context("invalid ListRollbacks params")?;
    let root = install_paths(params.store.as_deref(), params.user || config.install.user).0;
    Ok(serde_json::Value::Array(
        available_rollbacks(&root)?
            .into_iter()
            .map(|(installed, target)| {
                serde_json::json!({
                    "reference": installed_package_reference(&installed),
                    "current_version": installed.version,
                    "previous_version": target.version,
                })
            })
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
struct RollbackParams {
    package: String,
    #[serde(default)]
    allow_capability: Vec<String>,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
}

fn daemon_rollback(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: RollbackParams =
        serde_json::from_value(params).context("invalid Rollback params")?;
    let (from, to) = rollback_package_at(
        &params.package,
        params.store.as_deref(),
        params.user || config.install.user,
        &params.allow_capability,
    )?;
    Ok(serde_json::json!({
        "package": params.package,
        "from_version": from.version,
        "to_version": to.version,
    }))
}

/// How to order browse/search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SearchSort {
    /// The catalogue's own order (the historical behaviour).
    #[default]
    Catalogue,
    Name,
    /// Most recently published first.
    Recent,
}

impl SearchSort {
    fn parse(value: Option<&str>) -> Result<Self> {
        match value {
            None | Some("") | Some("catalogue") => Ok(Self::Catalogue),
            Some("name") => Ok(Self::Name),
            Some("recent") => Ok(Self::Recent),
            Some(other) => bail!("invalid sort {other}: expected name or recent"),
        }
    }
}

#[derive(Debug, Default)]
struct SearchOptions {
    /// Case-insensitive; matches any of a release's listed categories.
    category: Option<String>,
    /// Only releases that list no category at all. Ignored when `category`
    /// is set.
    uncategorised: bool,
    sort: SearchSort,
    limit: Option<usize>,
    offset: usize,
    provides: Option<String>,
}

/// Narrows, orders and pages already-matched results. Pure, so the CLI and
/// the daemon share one behaviour.
fn apply_search_options(
    mut results: Vec<SearchResult>,
    options: &SearchOptions,
) -> Vec<SearchResult> {
    if let Some(wanted) = options.category.as_deref().map(str::to_lowercase) {
        results.retain(|result| {
            result.app.as_ref().is_some_and(|app| {
                app.categories
                    .iter()
                    .any(|category| category.to_lowercase() == wanted)
            })
        });
    }
    if options.uncategorised && options.category.is_none() {
        results.retain(|result| {
            result
                .app
                .as_ref()
                .is_none_or(|app| app.categories.is_empty())
        });
    }
    if let Some(capability) = options.provides.as_deref() {
        results.retain(|result| result.provides.iter().any(|value| value == capability));
    }
    match options.sort {
        SearchSort::Catalogue => {}
        SearchSort::Name => results.sort_by_key(|r| (r.name.to_lowercase(), r.publisher.clone())),
        SearchSort::Recent => results.sort_by(|a, b| {
            b.published_at
                .cmp(&a.published_at)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }),
    }
    results
        .into_iter()
        .skip(options.offset)
        .take(options.limit.unwrap_or(usize::MAX))
        .collect()
}

/// How many distinct packages list no category, so a browse view can offer
/// them under "Uncategorised" instead of hiding them.
fn uncategorised_count(results: &[SearchResult]) -> usize {
    results
        .iter()
        .filter(|result| {
            result
                .app
                .as_ref()
                .is_none_or(|app| app.categories.is_empty())
        })
        .map(|result| (result.publisher.clone(), result.name.clone()))
        .collect::<HashSet<_>>()
        .len()
}

/// Every listed category with how many distinct packages carry it, most
/// populous first. Spelling variants ("Utility", "utility") are one category,
/// shown in its most common spelling (ties go to the capitalised one, since
/// uppercase sorts first), so the label does not depend on catalogue order.
fn category_counts(results: &[SearchResult]) -> Vec<(String, usize)> {
    #[derive(Default)]
    struct Entry {
        spellings: HashMap<String, usize>,
        packages: HashSet<(String, String)>,
    }
    let mut seen: HashMap<String, Entry> = HashMap::new();
    for result in results {
        for category in result.app.iter().flat_map(|app| &app.categories) {
            let entry = seen.entry(category.to_lowercase()).or_default();
            *entry.spellings.entry(category.clone()).or_default() += 1;
            entry
                .packages
                .insert((result.publisher.clone(), result.name.clone()));
        }
    }
    let mut counts: Vec<(String, usize)> = seen
        .into_values()
        .filter_map(|entry| {
            let display = entry
                .spellings
                .into_iter()
                .min_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)))?
                .0;
            Some((display, entry.packages.len()))
        })
        .collect();
    counts.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    counts
}

#[derive(Debug, Deserialize, Default)]
struct SearchParams {
    /// Empty (or omitted) matches everything, which is how a browse view
    /// lists the whole catalogue.
    #[serde(default)]
    query: String,
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    trusted_publisher: Vec<String>,
    #[serde(default)]
    pubkey: Option<String>,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    no_cache: bool,
    #[serde(default)]
    store: Option<PathBuf>,
    /// Also return publishers outside the trust list, each annotated with
    /// `"trust": "unknown"`, so a GUI can ask before trusting them. Without
    /// it the configured list filters results exactly as the CLI does.
    #[serde(default)]
    include_untrusted: bool,
    /// Only packages listing this category (case-insensitive).
    #[serde(default)]
    category: Option<String>,
    /// Only packages that list no category (ignored when `category` is set).
    #[serde(default)]
    uncategorised: bool,
    /// `name` or `recent`; omitted keeps the catalogue order.
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
    /// Only publishers in the daemon's trust list (an empty list trusts no
    /// one here, matching the `trust` field).
    #[serde(default)]
    only_trusted: bool,
    /// Only releases whose os/arch fit this machine.
    #[serde(default)]
    host_only: bool,
    /// Only releases that name this platform (`platform` tags), for example
    /// `omamobile`. Empty releases never match a filter.
    #[serde(default)]
    platform: Option<String>,
}

/// Runs the catalogue search and the trust/host filters. Category, order and
/// paging are applied afterwards by the caller, so a category list can be built
/// from the same set the browse view draws from.
async fn daemon_search_results(
    config: &Config,
    params: &SearchParams,
) -> Result<Vec<SearchResult>> {
    let relays = normalize_relays(params.relay.clone(), config);
    let trusted_publishers = if params.include_untrusted {
        Vec::new()
    } else {
        configured_publishers(params.trusted_publisher.clone(), config)?
    };
    let pubkey = params
        .pubkey
        .clone()
        .or_else(|| config.identity.pubkey.clone());
    let root = params.store.clone().unwrap_or_else(default_store);
    let mut results = search_matching_releases(
        &params.query,
        &relays,
        &trusted_publishers,
        pubkey.as_deref(),
        params.refresh,
        params.no_cache,
        &root,
    )
    .await?;
    if params.only_trusted {
        results.retain(|result| trust_status(config, &result.publisher) == "trusted");
    }
    if params.host_only {
        results.retain(|result| result.compatible);
    }
    if let Some(platform) = params.platform.as_deref() {
        results.retain(|result| {
            result
                .platforms
                .iter()
                .any(|value| value.eq_ignore_ascii_case(platform))
        });
    }
    Ok(results)
}

async fn daemon_search(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: SearchParams = serde_json::from_value(params).context("invalid Search params")?;
    let options = SearchOptions {
        category: params.category.clone(),
        uncategorised: params.uncategorised,
        sort: SearchSort::parse(params.sort.as_deref())?,
        limit: params.limit,
        offset: params.offset,
        provides: None,
    };
    let results = apply_search_options(daemon_search_results(config, &params).await?, &options);
    let mut value = serde_json::to_value(results)?;
    for item in value.as_array_mut().into_iter().flatten() {
        let status = item
            .get("publisher")
            .and_then(serde_json::Value::as_str)
            .map(|publisher| trust_status(config, publisher));
        let npub = item
            .get("publisher")
            .and_then(serde_json::Value::as_str)
            .map(display_publisher);
        if let (Some(status), Some(object)) = (status, item.as_object_mut()) {
            object.insert("trust".into(), status.into());
            if let Some(npub) = npub {
                object.insert("npub".into(), npub.into());
            }
        }
    }
    Ok(value)
}

/// `ListCategories`: the categories present in the catalogue, with how many
/// packages carry each. Takes the same filters as `Search` (trust, host,
/// refresh), so counts match what a browse view would then show.
/// A catalogue older than this is worth refreshing in the background (the GUI
/// does, and `npack search` says so).
const CATALOGUE_STALE_SECS: u64 = 6 * 3600;
/// `RefreshCatalogue` does not fetch again when the catalogue is this fresh,
/// which absorbs several callers asking at once.
const CATALOGUE_FRESH_SECS: u64 = 30;

/// "3 hours", "2 days", "under a minute": a catalogue's age in plain words.
fn human_age(seconds: u64) -> String {
    let plural = |count: u64, unit: &str| {
        if count == 1 {
            format!("1 {unit}")
        } else {
            format!("{count} {unit}s")
        }
    };
    match seconds {
        0..=59 => "under a minute".to_owned(),
        60..=3599 => plural(seconds / 60, "minute"),
        3600..=86_399 => plural(seconds / 3600, "hour"),
        _ => plural(seconds / 86_400, "day"),
    }
}

#[derive(Debug, Deserialize, Default)]
struct CatalogueParams {
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    pubkey: Option<String>,
    #[serde(default)]
    store: Option<PathBuf>,
}

/// What a client needs to decide whether to refresh: whether a catalogue
/// exists, when it was fetched, how big it is and whether it is stale.
fn catalogue_status_value(root: &Path, now: u64) -> Result<serde_json::Value> {
    Ok(match load_catalogue(root)? {
        None => serde_json::json!({
            "present": false,
            "stale": false,
            "stale_after_seconds": CATALOGUE_STALE_SECS,
        }),
        Some(catalogue) => {
            let age = now.saturating_sub(catalogue.created_at);
            serde_json::json!({
                "present": true,
                "created_at": catalogue.created_at,
                "age_seconds": age,
                "stale": age >= CATALOGUE_STALE_SECS,
                "stale_after_seconds": CATALOGUE_STALE_SECS,
                "releases": catalogue.releases.len(),
            })
        }
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
}

/// `CatalogueStatus`: read-only, no network.
fn daemon_catalogue_status(params: serde_json::Value) -> Result<serde_json::Value> {
    let params: CatalogueParams =
        serde_json::from_value(params).context("invalid CatalogueStatus params")?;
    let root = params.store.unwrap_or_else(default_store);
    catalogue_status_value(&root, unix_now())
}

/// `RefreshCatalogue`: downloads the catalogue from the relays and saves it,
/// returning the new status. A failed download leaves the old catalogue in
/// place. Callers asking at the same moment share one download.
async fn daemon_refresh_catalogue(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: CatalogueParams =
        serde_json::from_value(params).context("invalid RefreshCatalogue params")?;
    let config = state.config();
    let relays = normalize_relays(params.relay, &config);
    if relays.is_empty() {
        bail!("no relays configured; pass --relay or configure [network].relays");
    }
    let root = params.store.unwrap_or_else(default_store);
    let pubkey = params.pubkey.or_else(|| config.identity.pubkey.clone());
    let _one_at_a_time = state.refresh_gate.lock().await;
    let status = catalogue_status_value(&root, unix_now());
    if let Ok(status) = &status
        && status["age_seconds"]
            .as_u64()
            .is_some_and(|age| age < CATALOGUE_FRESH_SECS)
    {
        return Ok(status.clone());
    }
    let catalogue = fetch_catalogue_from_relays(&relays, pubkey.as_deref()).await?;
    save_refreshed_catalogue(&root, &catalogue)?;
    catalogue_status_value(&root, unix_now())
}

async fn daemon_list_categories(
    config: &Config,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: SearchParams =
        serde_json::from_value(params).context("invalid ListCategories params")?;
    let results = daemon_search_results(config, &params).await?;
    let mut entries: Vec<serde_json::Value> = category_counts(&results)
        .into_iter()
        .map(|(category, count)| serde_json::json!({ "category": category, "count": count }))
        .collect();
    // Packages with no category get their own entry, but only next to real
    // categories: on its own it would just repeat "All".
    let uncategorised = uncategorised_count(&results);
    if uncategorised > 0 && !entries.is_empty() {
        entries.push(serde_json::json!({
            "category": "Uncategorised", "count": uncategorised, "uncategorised": true
        }));
    }
    Ok(serde_json::Value::Array(entries))
}

#[derive(Debug, Deserialize)]
struct GetPackageParams {
    package: String,
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    requirement: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    arch: Option<String>,
    #[serde(default)]
    trusted_publisher: Vec<String>,
    #[serde(default)]
    store: Option<PathBuf>,
    #[serde(default)]
    user: bool,
    /// Resolve even when the publisher is outside the trust list; the result
    /// carries `"trust": "unknown"` instead of the request failing.
    #[serde(default)]
    include_untrusted: bool,
    /// Skip the local catalogue and ask the relays, as an install must.
    #[serde(default)]
    live: bool,
    /// Platform this machine is; releases naming another are skipped.
    #[serde(default)]
    platform: Option<String>,
}

async fn daemon_get_package(
    config: &Config,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: GetPackageParams =
        serde_json::from_value(params).context("invalid GetPackage params")?;
    let relays = configured_relays(params.relay, config)?;
    let trusted_publishers = if params.include_untrusted {
        Vec::new()
    } else {
        configured_publishers(params.trusted_publisher, config)?
    };
    let (publisher, name) = params
        .package
        .split_once('/')
        .map_or((None, params.package.as_str()), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });
    let use_user = params.user || config.install.user;
    let root = install_paths(params.store.as_deref(), use_user).0;
    let os = params.os.as_deref().unwrap_or(OS);
    let arch = params.arch.as_deref().unwrap_or(ARCH);
    let platform = params
        .platform
        .clone()
        .or_else(|| config.install.platform.clone());
    let local = if params.live {
        None
    } else {
        // Disk and CPU work: keep it off the async workers so other daemon
        // requests (icons, search) are not held up while the catalogue loads.
        let catalogue_root = params.store.clone().unwrap_or_else(default_store);
        let (root, name, publisher) = (root.clone(), name.to_owned(), publisher.clone());
        let (requirement, trusted) = (params.requirement.clone(), trusted_publishers.clone());
        let (os, arch) = (os.to_owned(), arch.to_owned());
        let platform = platform.clone();
        tokio::task::spawn_blocking(move || {
            resolve_release_locally(
                &catalogue_root,
                &root,
                &name,
                publisher.as_deref(),
                requirement.as_deref(),
                &trusted,
                &os,
                &arch,
                platform.as_deref(),
            )
        })
        .await?
    };
    let resolved = if let Some(local) = local {
        Ok(local)
    } else {
        let client = Client::default();
        for relay in &relays {
            client.add_relay(relay).await?;
        }
        connect_with_timeout(&client).await?;
        let live = resolve_release(
            &client,
            &root,
            name,
            publisher.as_deref(),
            params.requirement.as_deref(),
            &trusted_publishers,
            None,
            os,
            arch,
            platform.as_deref(),
        )
        .await;
        client.disconnect().await;
        live
    };
    let mut value = serde_json::to_value(resolved?)?;
    let status = value
        .get("publisher")
        .and_then(serde_json::Value::as_str)
        .map(|publisher| trust_status(config, publisher));
    let npub = value
        .get("publisher")
        .and_then(serde_json::Value::as_str)
        .map(display_publisher);
    if let (Some(status), Some(object)) = (status, value.as_object_mut()) {
        object.insert("trust".into(), status.into());
        if let Some(npub) = npub {
            object.insert("npub".into(), npub.into());
        }
        if let Some(verification) = object
            .get_mut("verification")
            .and_then(serde_json::Value::as_object_mut)
        {
            // The resolver treats an empty list as "trust anyone"; report the
            // daemon's stricter notion so a GUI never shows a false "trusted".
            verification.insert("publisher_trusted".into(), (status == "trusted").into());
        }
    }
    Ok(value)
}

#[derive(Debug, Deserialize, Default)]
struct ListInstalledParams {
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
}

fn daemon_list_installed(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: ListInstalledParams =
        serde_json::from_value(params).context("invalid ListInstalled params")?;
    let use_user = params.user || config.install.user;
    let root = install_paths(params.store.as_deref(), use_user).0;
    let mut value = serde_json::to_value(installed_packages(Some(&root))?)?;
    // Add the npub people recognise next to the hex key, as Search does.
    for item in value.as_array_mut().into_iter().flatten() {
        let npub = item
            .get("publisher")
            .and_then(serde_json::Value::as_str)
            .map(display_publisher);
        if let (Some(npub), Some(object)) = (npub, item.as_object_mut()) {
            object.insert("npub".into(), npub.into());
        }
    }
    Ok(value)
}

#[derive(Debug, Clone, Deserialize)]
struct InstallParams {
    package: String,
    #[serde(default)]
    requirement: Option<String>,
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    server: Vec<String>,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
    #[serde(default)]
    allow_capability: Vec<String>,
    /// Publishers (hex or npub) the user approved for this install only,
    /// without adding them to the trust list.
    #[serde(default)]
    trust_once: Vec<String>,
    /// Platform this machine is; releases naming another are skipped.
    #[serde(default)]
    platform: Option<String>,
    /// Per-install values keyed by install-input id. Kept only in memory.
    #[serde(default)]
    install_values: serde_json::Map<String, serde_json::Value>,
    /// Run in the background and return `{"transaction_id": N}` immediately
    /// instead of waiting for the install to finish.
    #[serde(default, rename = "async")]
    background: bool,
}

async fn daemon_install(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: InstallParams = serde_json::from_value(params).context("invalid Install params")?;
    if params.background {
        let daemon_state = state.clone();
        let id = state.start_transaction(move |cancel| async move {
            daemon_install_sync(&daemon_state.config(), params, Some(cancel)).await
        });
        return Ok(serde_json::json!({ "transaction_id": id }));
    }
    daemon_install_sync(&state.config(), params, None).await
}

#[derive(Debug, Deserialize)]
struct LocalFileParams {
    /// Absolute path of a `.npk` on this computer.
    path: PathBuf,
    /// Capabilities the person approved for this install (for example
    /// `service-manager`, for a package that adds a background service).
    #[serde(default)]
    allow_capability: Vec<String>,
    #[serde(default)]
    store: Option<PathBuf>,
    #[serde(default, rename = "async")]
    background: bool,
}

/// A local file is read and installed with the caller's own permissions, so it
/// is only offered by the per-user service. The system-wide one runs as root
/// and would read whatever path any local user names.
fn require_user_daemon(state: &DaemonState) -> Result<()> {
    if state.role == DaemonRole::System {
        bail!(
            "installing a file isn't available for everyone yet; switch to installing for just you"
        );
    }
    Ok(())
}

/// Reads a `.npk` from disk and checks it is what it says it is: a package
/// file with an embedded description, and whole (its recorded hash matches).
/// Nothing in it is run.
fn local_package(path: &Path) -> Result<Manifest> {
    if !path.is_absolute() {
        bail!("the file path must be absolute");
    }
    let is_npk = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("npk"));
    if !is_npk {
        bail!("{} is not a .npk file", path.display());
    }
    if !fs::metadata(path)
        .with_context(|| format!("reading {}", path.display()))?
        .is_file()
    {
        bail!("{} is not a file", path.display());
    }
    let manifest = load_embedded_manifest(path)?;
    verify_manifest(&manifest, path)?;
    Ok(manifest)
}

/// What a person should see before installing a package from a file: who it
/// says it is from (not verified: nothing signs a file), what it does, and
/// whether it can be installed right now.
fn local_preview(
    manifest: &Manifest,
    path: &Path,
    store: Option<&Path>,
) -> Result<serde_json::Value> {
    let root = install_paths(store, true).0;
    let blocked_by = ensure_dependencies_available(manifest, &root)
        .err()
        .map(|error| format!("{error:#}"));
    let post_install: Vec<String> = manifest
        .post_install
        .iter()
        .map(|action| format!("{} {}", action.action, action.path.display()))
        .collect();
    let needs_service = manifest
        .post_install
        .iter()
        .any(|action| action.action == "register-service");
    let needs_script = manifest
        .post_install
        .iter()
        .any(|action| action.action == "run-script");
    let mut required_capabilities = Vec::new();
    if needs_service {
        required_capabilities.push("service-manager");
    }
    if needs_script {
        required_capabilities.push("post-install-script");
    }
    Ok(serde_json::json!({
        "path": path,
        "file_name": path.file_name().map(|name| name.to_string_lossy().into_owned()),
        "size": fs::metadata(path)?.len(),
        "name": manifest.name,
        "version": manifest.version,
        "publisher": manifest.publisher,
        "npub": display_publisher(&manifest.publisher),
        // A file carries no signature, so the publisher is only what the
        // package says about itself.
        "signed": false,
        "sha256": manifest.sha256,
        "format": manifest.format,
        "compatible": (manifest.os == "any" || manifest.os == OS)
            && (manifest.arch == "any" || manifest.arch == ARCH),
        "dependencies": manifest.dependencies,
        "runtime_requires": manifest.runtime_requires,
        "post_install": post_install,
        "required_capabilities": required_capabilities,
        "app": Some(AppListing::from_app(&manifest.app)).filter(|listing| !listing.is_empty()),
        "blocked_by": blocked_by,
    }))
}

/// `InspectLocal`: reads a dropped `.npk` and describes it, installing nothing.
async fn daemon_inspect_local(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    require_user_daemon(state)?;
    let params: LocalFileParams =
        serde_json::from_value(params).context("invalid InspectLocal params")?;
    tokio::task::spawn_blocking(move || {
        let manifest = local_package(&params.path)?;
        local_preview(&manifest, &params.path, params.store.as_deref())
    })
    .await?
}

fn install_local_blocking(params: &LocalFileParams, user: bool) -> Result<serde_json::Value> {
    let manifest = local_package(&params.path)?;
    let installed = install_with_capabilities(
        &manifest,
        &params.path,
        params.store.as_deref(),
        user,
        &params.allow_capability,
    )?;
    Ok(serde_json::to_value(installed)?)
}

/// `InstallLocal`: installs a `.npk` from this computer, like `npack install
/// ./file.npk`. With `"async": true` it returns a transaction id to poll.
async fn daemon_install_local(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    require_user_daemon(state)?;
    let params: LocalFileParams =
        serde_json::from_value(params).context("invalid InstallLocal params")?;
    let user = state.config().install.user;
    if params.background {
        let id = state.start_transaction(move |_cancel| async move {
            tokio::task::spawn_blocking(move || install_local_blocking(&params, user)).await?
        });
        return Ok(serde_json::json!({ "transaction_id": id }));
    }
    tokio::task::spawn_blocking(move || install_local_blocking(&params, user)).await?
}

async fn daemon_install_sync(
    config: &Config,
    params: InstallParams,
    control: Option<Arc<TransactionControl>>,
) -> Result<serde_json::Value> {
    let package = params.package.clone();
    let mut config = config.clone();
    if !config.trust.publishers.is_empty() {
        config
            .trust
            .publishers
            .extend(params.trust_once.iter().cloned());
    }
    let config = &config;
    let input_metadata = daemon_get_package(
        config,
        serde_json::json!({
            "package": params.package.clone(),
            "requirement": params.requirement.clone(),
            "relay": params.relay.clone(),
            "user": params.user,
            "store": params.store.clone(),
            "live": true,
            "platform": params.platform.clone(),
        }),
    )
    .await?;
    let inputs: Vec<InstallInput> = serde_json::from_value(
        input_metadata
            .get("install_inputs")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
    )?;
    validate_install_values(&inputs, &params.install_values)?;
    install_remote_command(
        &package,
        params.requirement,
        params.relay,
        params.server,
        params.store.clone(),
        params.user,
        false,
        Vec::new(),
        None,
        None,
        false,
        false,
        params.allow_capability,
        params.platform,
        config,
        control,
    )
    .await?;
    let use_user = params.user || config.install.user;
    let root = install_paths(params.store.as_deref(), use_user).0;
    let (publisher, name) = package
        .split_once('/')
        .map_or((None, package.as_str()), |(publisher, name)| {
            (Some(normalize_publisher_reference(publisher)), name)
        });
    let installed = installed_packages(Some(&root))?
        .into_iter()
        .find(|candidate| {
            candidate.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| candidate.publisher == publisher)
        })
        .context("install reported success but the package was not found afterward")?;
    Ok(serde_json::to_value(installed)?)
}

#[derive(Debug, Deserialize)]
struct RemoveParams {
    package: String,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
}

fn daemon_remove(config: &Config, params: serde_json::Value) -> Result<serde_json::Value> {
    let params: RemoveParams = serde_json::from_value(params).context("invalid Remove params")?;
    let use_user = params.user || config.install.user;
    remove_package_at(&params.package, params.store.as_deref(), use_user)?;
    Ok(serde_json::json!({ "removed": params.package }))
}

#[derive(Debug, Serialize)]
struct UpdateOutcome {
    reference: String,
    previous_version: String,
    updated: bool,
    new_version: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct UpdateParams {
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    server: Vec<String>,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
    #[serde(default)]
    allow_capability: Vec<String>,
    /// Platform this machine is; releases naming another are skipped.
    #[serde(default)]
    platform: Option<String>,
    /// Run in the background and return `{"transaction_id": N}` immediately
    /// instead of waiting for every package to finish updating.
    #[serde(default, rename = "async")]
    background: bool,
}

async fn daemon_update(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: UpdateParams = serde_json::from_value(params).context("invalid Update params")?;
    if params.background {
        let daemon_state = state.clone();
        let id = state.start_transaction(move |cancel| async move {
            daemon_update_sync(&daemon_state.config(), params, Some(cancel)).await
        });
        return Ok(serde_json::json!({ "transaction_id": id }));
    }
    daemon_update_sync(&state.config(), params, None).await
}

async fn daemon_update_sync(
    config: &Config,
    params: UpdateParams,
    control: Option<Arc<TransactionControl>>,
) -> Result<serde_json::Value> {
    let use_user = params.user || config.install.user;
    let root = install_paths(params.store.as_deref(), use_user).0;
    let mut installed = installed_packages(Some(&root))?;
    if let Some(package) = &params.package {
        let (publisher, name) = package
            .split_once('/')
            .map_or((None, package.as_str()), |(publisher, name)| {
                (Some(normalize_publisher_reference(publisher)), name)
            });
        installed.retain(|candidate| {
            candidate.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| candidate.publisher == publisher)
        });
        if installed.is_empty() {
            bail!("{package} is not installed");
        }
    }
    let mut outcomes = Vec::new();
    for package in installed {
        if control
            .as_deref()
            .is_some_and(TransactionControl::is_cancelled)
        {
            bail!("update cancelled");
        }
        let reference = installed_package_reference(&package);
        if let Some(control) = &control {
            control.set_progress("updating", Some(&reference), None);
        }
        let result = install_remote_command(
            &reference,
            Some(format!(">{}", package.version)),
            params.relay.clone(),
            params.server.clone(),
            params.store.clone(),
            params.user,
            false,
            Vec::new(),
            None,
            None,
            false,
            false,
            params.allow_capability.clone(),
            params.platform.clone(),
            config,
            control.clone(),
        )
        .await;
        match result {
            Ok(()) => {
                let new_version = installed_packages(Some(&root))?
                    .into_iter()
                    .find(|candidate| {
                        candidate.name == package.name && candidate.publisher == package.publisher
                    })
                    .map(|candidate| candidate.version);
                outcomes.push(UpdateOutcome {
                    reference,
                    previous_version: package.version,
                    updated: true,
                    new_version,
                });
            }
            Err(error)
                if error.to_string()
                    == format!("no verified release found for {}", package.name) =>
            {
                outcomes.push(UpdateOutcome {
                    reference,
                    previous_version: package.version,
                    updated: false,
                    new_version: None,
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(serde_json::to_value(outcomes)?)
}

#[derive(Debug, Deserialize)]
struct TransactionIdParams {
    transaction_id: u64,
}

fn daemon_get_transaction(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: TransactionIdParams =
        serde_json::from_value(params).context("invalid GetTransaction params")?;
    let transactions = state.transactions.lock().unwrap();
    let entry = transactions
        .get(&params.transaction_id)
        .context("unknown transaction_id")?;
    let mut value = serde_json::to_value(&entry.status)?;
    if matches!(entry.status, TransactionStatus::Running)
        && let serde_json::Value::Object(fields) = &mut value
    {
        fields.insert(
            "progress".to_owned(),
            serde_json::to_value(entry.control.snapshot())?,
        );
    }
    Ok(value)
}

fn daemon_cancel_transaction(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: TransactionIdParams =
        serde_json::from_value(params).context("invalid CancelTransaction params")?;
    let transactions = state.transactions.lock().unwrap();
    let entry = transactions
        .get(&params.transaction_id)
        .context("unknown transaction_id")?;
    entry.control.request_cancel();
    Ok(serde_json::json!({ "cancel_requested": true }))
}

#[derive(Debug, Serialize)]
struct UpdateStatus {
    reference: String,
    current_version: String,
    available_version: Option<String>,
    /// Set when the installed release has been revoked by its publisher; the
    /// text is the publisher's stated reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked: Option<String>,
    /// The publisher's "what's new" for the available version, when listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    release_notes: Option<String>,
    /// The publisher's stated download size of the available version.
    #[serde(skip_serializing_if = "Option::is_none")]
    download_size: Option<u64>,
    /// Capabilities the available version's post-install actions need, so a
    /// client can ask before an update instead of failing the install.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_capabilities: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct CheckUpdatesParams {
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    relay: Vec<String>,
    #[serde(default)]
    trusted_publisher: Vec<String>,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
    /// Platform this machine is; releases naming another are skipped.
    #[serde(default)]
    platform: Option<String>,
}

async fn daemon_check_updates(
    config: &Config,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: CheckUpdatesParams =
        serde_json::from_value(params).context("invalid CheckUpdates params")?;
    Ok(serde_json::to_value(
        check_updates_core(config, params).await?,
    )?)
}

/// Looks up the newest release of each installed package (or one package) and
/// whether the installed release has been revoked. Silent: callers decide how
/// to present it.
async fn check_updates_core(
    config: &Config,
    params: CheckUpdatesParams,
) -> Result<Vec<UpdateStatus>> {
    let relays = configured_relays(params.relay, config)?;
    let trusted_publishers = configured_publishers(params.trusted_publisher, config)?;
    let platform = params
        .platform
        .clone()
        .or_else(|| config.install.platform.clone());
    let use_user = params.user || config.install.user;
    let root = install_paths(params.store.as_deref(), use_user).0;
    let mut installed = installed_packages(Some(&root))?;
    if let Some(package) = &params.package {
        let (publisher, name) = package
            .split_once('/')
            .map_or((None, package.as_str()), |(publisher, name)| {
                (Some(normalize_publisher_reference(publisher)), name)
            });
        installed.retain(|candidate| {
            candidate.name == name
                && publisher
                    .as_deref()
                    .is_none_or(|publisher| candidate.publisher == publisher)
        });
        if installed.is_empty() {
            bail!("{package} is not installed");
        }
    }
    // Read the same catalogue Browse shows, so the two never disagree. Only a
    // person with no catalogue yet falls back to asking the relays directly.
    let catalogue_root = params.store.clone().unwrap_or_else(default_store);
    if let Some(catalogue) = load_catalogue(&catalogue_root)? {
        let mut statuses = catalogue_updates(&catalogue, &installed, OS, ARCH, platform.as_deref());
        // Best effort: fresher revocations than the catalogue holds.
        let mut revocations = catalogue.revocations.clone();
        let client = Client::default();
        let mut reachable = false;
        for relay in &relays {
            reachable |= client.add_relay(relay).await.is_ok();
        }
        if reachable && connect_with_timeout(&client).await.is_ok() {
            revocations.extend(fetch_revocation_events(&client, &installed).await);
        }
        client.disconnect().await;
        for (status, package) in statuses.iter_mut().zip(&installed) {
            status.revoked = installed_revocation_reason(package, &revocations);
        }
        return Ok(statuses);
    }
    let client = Client::default();
    for relay in &relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    let mut statuses = Vec::new();
    for package in &installed {
        let requirement = format!(">{}", package.version);
        let available = match resolve_release(
            &client,
            &root,
            &package.name,
            Some(&package.publisher),
            Some(&requirement),
            &trusted_publishers,
            None,
            OS,
            ARCH,
            platform.as_deref(),
        )
        .await
        {
            Ok(resolved) => Some((
                resolved.version,
                resolved
                    .app
                    .as_ref()
                    .and_then(|app| app.release_notes.clone()),
                resolved.app.as_ref().and_then(|app| app.download_size),
                resolved
                    .details
                    .as_ref()
                    .map(|details| {
                        post_install_capabilities(details.post_install.iter().map(String::as_str))
                    })
                    .unwrap_or_default(),
            )),
            Err(error)
                if error.to_string()
                    == format!("no verified release found for {}", package.name) =>
            {
                None
            }
            Err(error) => {
                client.disconnect().await;
                return Err(error);
            }
        };
        statuses.push(UpdateStatus {
            reference: installed_package_reference(package),
            current_version: package.version.clone(),
            available_version: available.as_ref().map(|(version, ..)| version.clone()),
            revoked: None,
            release_notes: available.as_ref().and_then(|(_, notes, ..)| notes.clone()),
            download_size: available.as_ref().and_then(|(.., size, _)| *size),
            required_capabilities: available
                .as_ref()
                .map(|(.., capabilities)| capabilities.clone())
                .unwrap_or_default(),
        });
    }
    // Best effort: failing to read revocations must not hide the update list.
    let revocations = fetch_revocation_events(&client, &installed).await;
    client.disconnect().await;
    for (status, package) in statuses.iter_mut().zip(&installed) {
        status.revoked = installed_revocation_reason(package, &revocations);
    }
    Ok(statuses)
}

/// The newest release of each installed package that the catalogue knows of:
/// same publisher and name, valid, installable, not revoked, for this
/// os/arch, and newer than what is installed. Pure, so it is tested directly.
/// Trust is not applied here: the publisher is the one already installed from.
fn catalogue_updates(
    catalogue: &Catalogue,
    installed: &[InstalledPackage],
    target_os: &str,
    target_arch: &str,
    target_platform: Option<&str>,
) -> Vec<UpdateStatus> {
    let revoked = revocation_pairs(&catalogue.revocations);
    installed
        .iter()
        .map(|package| {
            let current = Version::parse(&package.version).ok();
            let publisher = PublicKey::parse(&package.publisher)
                .map(|key| key.to_hex())
                .unwrap_or_else(|_| package.publisher.clone());
            let best = catalogue
                .releases
                .iter()
                .filter(|event| event.pubkey.to_hex() == publisher)
                .filter(|event| tag_value(event, "name") == Some(package.name.as_str()))
                .filter(|event| matches!(tag_value(event, "kind"), None | Some("package")))
                .filter(|event| release_matches_target(event, target_os, target_arch))
                .filter(|event| release_matches_platform(event, target_platform))
                .filter(|event| event.verify().is_ok() && release_event_is_v1(event))
                .filter(|event| {
                    !revoked
                        .iter()
                        .any(|(who, id)| who == &event.pubkey.to_hex() && id == &event.id.to_hex())
                })
                .filter_map(|event| {
                    let version = Version::parse(tag_value(event, "version")?).ok()?;
                    Some((version, event))
                })
                .filter(|(version, _)| current.as_ref().is_some_and(|current| version > current))
                .max_by_key(|(version, event)| (version.clone(), event.created_at, event.id));
            let app = best
                .as_ref()
                .map(|(_, event)| app_metadata_from_event(event));
            let required_capabilities = best
                .as_ref()
                .map(|(_, event)| {
                    release_details(event)
                        .map(|details| {
                            post_install_capabilities(
                                details.post_install.iter().map(String::as_str),
                            )
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            UpdateStatus {
                reference: installed_package_reference(package),
                current_version: package.version.clone(),
                available_version: best.as_ref().map(|(version, _)| version.to_string()),
                revoked: None,
                release_notes: app.as_ref().and_then(|app| app.release_notes.clone()),
                download_size: app.as_ref().and_then(|app| app.download_size),
                required_capabilities,
            }
        })
        .collect()
}

/// The revocation events (kind 9901) published by the authors of the
/// installed packages. Returns nothing rather than failing when relays can't
/// be queried.
async fn fetch_revocation_events(client: &Client, installed: &[InstalledPackage]) -> Vec<Event> {
    let authors: Vec<PublicKey> = installed
        .iter()
        .filter_map(|package| PublicKey::parse(&package.publisher).ok())
        .collect();
    if authors.is_empty() {
        return Vec::new();
    }
    client
        .fetch_events(
            Filter::new()
                .kind(Kind::Custom(REVOCATION_KIND))
                .authors(authors)
                .limit(500),
        )
        .timeout(std::time::Duration::from_secs(10))
        .await
        .map(|events| events.into_iter().collect())
        .unwrap_or_default()
}

/// Why the installed release was revoked, if its publisher revoked it. A
/// revocation counts only when it is a valid signed v1 event from the
/// package's own publisher naming this exact name, version and artifact hash.
fn installed_revocation_reason(
    package: &InstalledPackage,
    revocations: &[Event],
) -> Option<String> {
    revocations
        .iter()
        .filter(|event| {
            event.pubkey.to_hex() == package.publisher
                && revocation_event_is_v1(event)
                && event.verify().is_ok()
                && tag_value(event, "name") == Some(package.name.as_str())
                && tag_value(event, "version") == Some(package.version.as_str())
                && tag_value(event, "x")
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(&package.sha256))
        })
        .find_map(|event| tag_value(event, "reason"))
        .map(|reason| clean_listing_text(reason, 200, false).unwrap_or_else(|| "revoked".into()))
}

fn verify_release_event(event: &Event, manifest: &Manifest) -> Result<()> {
    if event.kind.as_u16() != RELEASE_KIND {
        bail!(
            "expected npack release event kind {RELEASE_KIND}, got {}",
            event.kind
        );
    }
    event
        .verify()
        .context("invalid Nostr event ID or signature")?;
    if let Ok(publisher) = PublicKey::parse(&manifest.publisher)
        && event.pubkey != publisher
    {
        bail!("release event signer does not match manifest publisher");
    }
    let expected_artifact = manifest
        .artifact_event
        .as_deref()
        .context("release manifests must include an artifact event")?;
    let expected_d = format!("{}/{}/{}", manifest.name, manifest.version, manifest.arch);
    let actual_d = tag_value(event, "d").context("release event is missing d tag")?;
    if actual_d != expected_d {
        bail!("release event d mismatch: expected {expected_d}, got {actual_d}");
    }
    for (kind, expected) in [
        ("v", PROTOCOL_VERSION),
        ("name", manifest.name.as_str()),
        ("version", manifest.version.as_str()),
        ("os", manifest.os.as_str()),
        ("arch", manifest.arch.as_str()),
        ("format", manifest.format.as_str()),
        ("x", manifest.sha256.to_ascii_lowercase().as_str()),
        ("artifact", expected_artifact),
    ] {
        let actual = event
            .tags
            .iter()
            .find(|tag| tag.kind() == kind)
            .and_then(Tag::content)
            .with_context(|| format!("release event is missing {kind} tag"))?;
        if actual != expected {
            bail!("release event {kind} mismatch: expected {expected}, got {actual}");
        }
    }
    let event_manifest = manifest_from_release(event, &manifest.artifact, &manifest.sha256)?;
    if event_manifest.dependencies != manifest.dependencies
        || event_manifest.conflicts != manifest.conflicts
        || event_manifest.runtime_requires != manifest.runtime_requires
        || event_manifest.provides != manifest.provides
        || event_manifest.platforms != manifest.platforms
        || event_manifest.post_install != manifest.post_install
        || event_manifest.artifact_event != manifest.artifact_event
        || event_manifest.repo != manifest.repo
        || event_manifest.commit != manifest.commit
        || event_manifest.kind != manifest.kind
        || event_manifest.fork_of != manifest.fork_of
    {
        bail!("release event metadata does not match the package manifest");
    }
    // Events published before store-listing tags existed carry none; only an
    // event that does carry them must agree with the manifest.
    if event_has_app_tags(event)
        && AppListing::from_app(&event_manifest.app).without_publish_facts()
            != AppListing::from_app(&manifest.app).without_publish_facts()
    {
        bail!("release event app listing does not match the package manifest");
    }
    Ok(())
}

fn release_event_is_v1(event: &Event) -> bool {
    if event.kind.as_u16() != RELEASE_KIND || tag_value(event, "v") != Some(PROTOCOL_VERSION) {
        return false;
    }
    if [
        "d",
        "v",
        "name",
        "version",
        "os",
        "arch",
        "format",
        "x",
        "artifact",
        "repo",
        "commit",
        "kind",
        "fork-of",
        "summary",
        "description",
        "homepage",
        "license",
        "release-date",
        "icon",
        "release-notes",
        "support",
        "download-size",
        "installed-size",
    ]
    .iter()
    .any(|kind| event.tags.iter().filter(|tag| tag.kind() == *kind).count() > 1)
    {
        return false;
    }
    let Some(hash) = tag_value(event, "x") else {
        return false;
    };
    hash.len() == 64
        && hash.chars().all(|character| character.is_ascii_hexdigit())
        && ["d", "name", "version", "os", "arch", "format", "artifact"]
            .iter()
            .all(|kind| tag_value(event, kind).is_some())
        && event
            .tags
            .iter()
            .filter(|tag| tag.kind() == "platform")
            .all(|tag| {
                tag.content().is_some_and(|value| {
                    let value = value.trim().to_ascii_lowercase();
                    !value.is_empty()
                        && value
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                })
            })
}

fn revocation_event_is_v1(event: &Event) -> bool {
    if event.kind.as_u16() != REVOCATION_KIND
        || tag_value(event, "v") != Some(PROTOCOL_VERSION)
        || ["v", "e", "name", "version", "x", "reason"]
            .iter()
            .any(|kind| event.tags.iter().filter(|tag| tag.kind() == *kind).count() != 1)
    {
        return false;
    }
    let Some(release_id) = tag_value(event, "e") else {
        return false;
    };
    if release_id.parse::<EventId>().is_err() {
        return false;
    }
    let Some(name) = tag_value(event, "name") else {
        return false;
    };
    if validate_package_name(name, "revocation package name").is_err() {
        return false;
    }
    tag_value(event, "version").is_some_and(|version| Version::parse(version).is_ok())
        && tag_value(event, "x")
            .is_some_and(|hash| hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
        && tag_value(event, "reason").is_some_and(|reason| !reason.trim().is_empty())
}

fn validate_artifact_event(event: &Event, publisher: &PublicKey, sha256: &str) -> Result<()> {
    if event.kind.as_u16() != 1063 {
        bail!("expected NIP-94 artifact event kind:1063");
    }
    event
        .verify()
        .context("invalid NIP-94 artifact event signature")?;
    if &event.pubkey != publisher {
        bail!("artifact event publisher does not match release publisher");
    }
    let artifact_hash = tag_value(event, "x").context("artifact event has no SHA-256 tag")?;
    if artifact_hash != sha256 || artifact_hash.len() != 64 || !artifact_hash.is_ascii() {
        bail!("artifact event SHA-256 does not match release");
    }
    if hex::decode(artifact_hash).is_err() {
        bail!("artifact event SHA-256 is not valid hexadecimal");
    }
    let mime = tag_value(event, "m").context("artifact event has no MIME type")?;
    if mime != "application/zstd" {
        bail!("artifact event MIME type must be application/zstd");
    }
    if !event.tags.iter().any(|tag| tag.kind() == "url") {
        bail!("artifact event has no download URL");
    }
    Ok(())
}

fn sign_release_event(manifest: &Manifest, secret_hex: &str, created_at: u64) -> Result<Event> {
    let keys = Keys::parse(secret_hex).context("secret key must be hex or nsec")?;
    if let Ok(publisher) = PublicKey::parse(&manifest.publisher)
        && keys.public_key() != publisher
    {
        bail!("release signer does not match manifest publisher");
    }
    let artifact_event = manifest
        .artifact_event
        .as_deref()
        .context("release manifests must include an artifact event")?;
    let mut tags = vec![
        vec![
            "d".into(),
            format!("{}/{}/{}", manifest.name, manifest.version, manifest.arch),
        ],
        vec!["v".into(), PROTOCOL_VERSION.into()],
        vec!["name".into(), manifest.name.clone()],
        vec!["version".into(), manifest.version.clone()],
        vec!["os".into(), manifest.os.clone()],
        vec!["arch".into(), manifest.arch.clone()],
        vec!["format".into(), manifest.format.clone()],
        vec!["x".into(), manifest.sha256.to_ascii_lowercase()],
    ];
    tags.push(vec!["artifact".into(), artifact_event.into()]);
    if let Some(repo) = &manifest.repo {
        tags.push(vec!["repo".into(), repo.clone()]);
    }
    if let Some(commit) = &manifest.commit {
        tags.push(vec!["commit".into(), commit.clone()]);
    }
    if let Some(kind) = &manifest.kind {
        tags.push(vec!["kind".into(), kind.clone()]);
    }
    if let Some(fork) = &manifest.fork_of {
        tags.push(vec![
            "fork-of".into(),
            fork.publisher.clone(),
            fork.name.clone(),
            fork.release.clone(),
        ]);
    }
    for dependency in &manifest.dependencies {
        let mut tag = vec!["depends".into()];
        if let Some(publisher) = &dependency.publisher {
            tag.push(publisher.clone());
        }
        tag.push(dependency.name.clone());
        tag.push(dependency.requirement.clone());
        tags.push(tag);
    }
    for conflict in &manifest.conflicts {
        let mut tag = vec!["conflicts".into()];
        if let Some(publisher) = &conflict.publisher {
            tag.push(publisher.clone());
        }
        tag.push(conflict.name.clone());
        tag.push(conflict.requirement.clone());
        tags.push(tag);
    }
    for requirement in &manifest.runtime_requires {
        tags.push(vec!["requires".into(), requirement.clone()]);
    }
    for provided in &manifest.provides {
        tags.push(vec!["provides".into(), provided.clone()]);
    }
    for platform in &manifest.platforms {
        tags.push(vec!["platform".into(), platform.clone()]);
    }
    for action in &manifest.post_install {
        tags.push(vec![
            "post-install".into(),
            action.action.clone(),
            action.path.to_string_lossy().into_owned(),
        ]);
    }
    for input in &manifest.app.install_inputs {
        tags.push(vec!["install-input".into(), serde_json::to_string(input)?]);
    }
    tags.extend(AppListing::from_app(&manifest.app).tags());
    let content = format!(
        "npack release {}/{} {}",
        manifest.publisher, manifest.name, manifest.version
    );
    let tags = tags
        .into_iter()
        .map(Tag::parse)
        .collect::<Result<Vec<_>, _>>()?;
    EventBuilder::new(Kind::Custom(RELEASE_KIND), content)
        .tags(tags)
        .custom_created_at(Timestamp::from(created_at))
        .finalize(&keys)
        .map_err(Into::into)
}

/// Uploads `bytes` to the first Blossom server that accepts them and returns
/// the blob's URL and SHA-256, insisting the server reports the hash we expect.
async fn upload_to_blossom(
    servers: &[String],
    bytes: &[u8],
    mime: &str,
    keys: &Keys,
    what: &str,
) -> Result<(String, String)> {
    let expected = Sha256Hash::hash(bytes);
    let mut failures = Vec::new();
    for server in servers {
        let upload = tokio::time::timeout(
            std::time::Duration::from_secs(NETWORK_TIMEOUT_SECS),
            BlossomClient::new(Url::parse(server)?).upload_blob(
                bytes.to_vec(),
                Some(mime.into()),
                None,
                Some(keys),
            ),
        )
        .await;
        match upload {
            Ok(Ok(candidate)) if candidate.sha256 == expected => {
                return Ok((candidate.url.to_string(), expected.to_string()));
            }
            Ok(Ok(candidate)) => failures.push(format!(
                "{server}: returned hash {} instead of {}",
                candidate.sha256, expected
            )),
            Ok(Err(error)) => failures.push(format!("{server}: {error}")),
            Err(_) => failures.push(format!("{server}: timed out")),
        }
    }
    bail!(
        "no Blossom server accepted {what}; attempts: {}",
        failures.join("; ")
    )
}

/// Reads one regular file out of an `.npk`, refusing anything over `max_bytes`.
fn read_npk_file(archive_path: &Path, wanted: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let decoder = zstd::Decoder::new(fs::File::open(archive_path)?)?;
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.components().ne(wanted.components()) {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            bail!("{} is not a regular file in the package", wanted.display());
        }
        if entry.size() > max_bytes as u64 {
            bail!(
                "{} is {} bytes; the limit is {max_bytes}",
                wanted.display(),
                entry.size()
            );
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        return Ok(bytes);
    }
    bail!("{} not found in the package", wanted.display())
}

/// Total size of the regular files in an `.npk` (what installing it writes).
fn installed_size_of(archive_path: &Path) -> Result<u64> {
    let decoder = zstd::Decoder::new(fs::File::open(archive_path)?)?;
    let mut archive = tar::Archive::new(decoder);
    let mut total = 0u64;
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.header().entry_type().is_file() {
            total = total.saturating_add(entry.size());
        }
    }
    Ok(total)
}

/// What is missing from a manifest's store listing, in words a publisher can
/// act on. A release without these still publishes and installs; stores just
/// have little to show, and it cannot appear under a category.
fn listing_warnings(manifest: &Manifest) -> Vec<String> {
    if manifest
        .kind
        .as_deref()
        .is_some_and(|kind| kind != "package")
    {
        return Vec::new();
    }
    let app = &manifest.app;
    let mut missing = Vec::new();
    if app.summary.as_deref().is_none_or(|s| s.trim().is_empty()) {
        missing.push("summary");
    }
    if app.categories.is_empty() {
        missing.push("categories");
    }
    if missing.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "this release has no {}, so stores cannot describe it or list it under a category; add an \"app\" section to the manifest (summary, categories, ...) and publish again",
        missing.join(" or ")
    )]
}

async fn publish_icon(
    archive_path: &Path,
    icon_path: &Path,
    servers: &[String],
    icon_url: Option<&str>,
    keys: &Keys,
) -> Result<IconBlob> {
    let bytes = read_npk_file(archive_path, icon_path, MAX_ICON_BYTES)?;
    let mime = icon_media_type(&bytes)?;
    if let Some(url) = icon_url {
        return hosted_icon(url, &bytes);
    }
    let (url, sha256) = upload_to_blossom(servers, &bytes, mime, keys, "the icon").await?;
    Ok(IconBlob { url, sha256 })
}

/// An icon the publisher already hosts at `url` (nothing is uploaded). The
/// signed hash is of the icon inside the package, so a file at `url` that
/// differs is rejected by every client rather than shown.
fn hosted_icon(url: &str, bytes: &[u8]) -> Result<IconBlob> {
    let parsed = Url::parse(url).context("--icon-url is not a valid URL")?;
    if parsed.scheme() != "https" || !is_http_url(url) {
        bail!("--icon-url must be an https URL");
    }
    Ok(IconBlob {
        url: url.to_string(),
        sha256: hex::encode(Sha256::digest(bytes)),
    })
}

async fn publish_release(
    manifest_path: &Path,
    secret_hex: &str,
    relays: &[String],
    servers: &[String],
    artifact_urls: &[String],
    icon_url: Option<&str>,
    user_pubkey: Option<&str>,
) -> Result<()> {
    let manifest = load_manifest(manifest_path)?;
    verify_manifest(&manifest, manifest_path)?;
    let keys = Keys::parse(secret_hex).context("secret key must be hex or nsec")?;
    let publisher = PublicKey::parse(&manifest.publisher)
        .context("publish manifest publisher must be an npub or hex public key")?;
    if keys.public_key() != publisher {
        bail!("publish signer does not match manifest publisher");
    }
    let artifact_path = artifact_path(&manifest, manifest_path);
    let bytes = fs::read(&artifact_path)?;
    // `--artifact-url` lets a publisher reference a `.npk` already hosted
    // somewhere else (a GitHub raw file or release asset, an S3 object, a
    // plain web server), skipping the Blossom upload entirely; the two are
    // not exclusive -- uploading to a Blossom server as well as naming
    // direct URLs publishes a release with every location as a mirror.
    let mut urls: Vec<String> = Vec::new();
    if !servers.is_empty() {
        let (artifact_url, _) =
            upload_to_blossom(servers, &bytes, "application/zstd", &keys, "the artifact").await?;
        urls.push(artifact_url);
    }
    urls.extend(artifact_urls.iter().cloned());
    if urls.is_empty() {
        bail!(
            "no artifact location: pass --server to upload to a Blossom server, --artifact-url for an artifact already hosted elsewhere, or both"
        );
    }
    let artifact_event = sign_artifact_event(&manifest, &urls, bytes.len(), &keys)?;
    let mut release_manifest = manifest.clone();
    release_manifest.artifact_event = Some(artifact_event.id.to_hex());
    for warning in listing_warnings(&manifest) {
        eprintln!("warning: {warning}");
    }
    if manifest.format == "npk" {
        match pathcheck::load_npk(&artifact_path) {
            Ok(entries) => {
                let allow = pathcheck::allow_from_entries(&entries);
                print_path_findings(&pathcheck::check(
                    &entries,
                    &pathcheck::Options {
                        source_root: None,
                        allow: &allow,
                    },
                ));
            }
            Err(error) => {
                eprintln!("warning: could not check the package for fixed paths: {error:#}")
            }
        }
    }
    release_manifest.app.download_size = Some(bytes.len() as u64);
    match installed_size_of(&artifact_path) {
        Ok(size) => release_manifest.app.installed_size = Some(size),
        Err(error) => eprintln!("warning: release published without an installed size: {error:#}"),
    }
    if let Some(icon_path) = &manifest.app.icon {
        // The icon is also published on its own so a store can show it before
        // the package is downloaded. A failure here costs the listing its
        // icon, not the release, so it warns instead of aborting.
        match publish_icon(&artifact_path, icon_path, servers, icon_url, &keys).await {
            Ok(icon) => release_manifest.app.icon_blob = Some(icon),
            Err(error) => eprintln!("warning: release published without a store icon: {error:#}"),
        }
    }
    let created_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let release_event = sign_release_event(&release_manifest, secret_hex, created_at)?;

    let client = Client::default();
    for relay in relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    add_user_write_relays(&client, user_pubkey).await?;
    client
        .send_event(&artifact_event)
        .await
        .context("publishing NIP-94 artifact event")?;
    client
        .send_event(&release_event)
        .await
        .context("publishing package release event")?;
    client.disconnect().await;
    println!("artifact event: {}", artifact_event.id);
    println!("release event: {}", release_event.id);
    Ok(())
}

async fn publish_announcement(
    content: Option<&str>,
    release_event_path: Option<&Path>,
    secret_hex: &str,
    relays: &[String],
    user_pubkey: Option<&str>,
) -> Result<()> {
    let keys = Keys::parse(secret_hex).context("secret key must be hex or nsec")?;
    let release = release_event_path
        .map(|path| -> Result<Event> {
            let event: Event = serde_json::from_slice(
                &fs::read(path)
                    .with_context(|| format!("reading release event {}", path.display()))?,
            )?;
            if event.kind.as_u16() != RELEASE_KIND || !release_event_is_v1(&event) {
                bail!("release event is not a valid npack kind:{RELEASE_KIND} event");
            }
            event
                .verify()
                .context("release event has invalid signature")?;
            Ok(event)
        })
        .transpose()?;
    let (content, tags) = if let Some(release) = &release {
        let package = tag_value(release, "name").context("release has no package name")?;
        let version = tag_value(release, "version").context("release has no version")?;
        let event_uri = release.to_nostr_uri()?;
        let generated = format!(
            "npack release {package} {version}\n\nPackage: {package}\nVersion: {version}\nOS: {}\nArchitecture: {}\nSHA-256: {}\n\nRelease event: {event_uri}",
            tag_value(release, "os").unwrap_or("any"),
            tag_value(release, "arch").unwrap_or("any"),
            tag_value(release, "x").unwrap_or("unknown"),
        );
        let content = content.map(str::to_owned).unwrap_or(generated);
        let tags = vec![
            Tag::parse(vec![
                "e".into(),
                release.id.to_hex(),
                "".into(),
                "mention".into(),
            ])?,
            Tag::parse(vec![String::from("t"), String::from("npack")])?,
            Tag::parse(vec![String::from("t"), package.to_owned()])?,
        ];
        (content, tags)
    } else {
        let content = content.context("announcement text or --release-event is required")?;
        (
            content.to_owned(),
            vec![Tag::parse(vec![String::from("t"), String::from("npack")])?],
        )
    };
    let event = EventBuilder::new(Kind::TextNote, content)
        .tags(tags)
        .finalize(&keys)?;
    let client = Client::default();
    for relay in relays {
        client.add_relay(relay).await?;
    }
    connect_with_timeout(&client).await?;
    add_user_write_relays(&client, user_pubkey).await?;
    client
        .send_event(&event)
        .await
        .context("publishing Nostr announcement")?;
    client.disconnect().await;
    println!("announcement event: {}", event.id);
    println!(
        "publisher: {}",
        display_publisher(&keys.public_key().to_hex())
    );
    Ok(())
}

fn sign_artifact_event(
    manifest: &Manifest,
    urls: &[String],
    size: usize,
    keys: &Keys,
) -> Result<Event> {
    let mut tags = vec![
        Tag::parse(vec!["m".to_owned(), "application/zstd".to_owned()])?,
        Tag::parse(vec!["x".to_owned(), manifest.sha256.to_ascii_lowercase()])?,
        Tag::parse(vec!["size".to_owned(), size.to_string()])?,
    ];
    for url in urls {
        tags.push(Tag::parse(vec!["url".to_owned(), url.clone()])?);
    }
    EventBuilder::new(Kind::Custom(1063), manifest.name.clone())
        .tags(tags)
        .finalize(keys)
        .map_err(Into::into)
}

fn sign_revocation_event(
    release: &Event,
    secret_hex: &str,
    reason: &str,
    created_at: u64,
) -> Result<Event> {
    if release.kind.as_u16() != RELEASE_KIND {
        bail!("can only revoke a kind:{RELEASE_KIND} release event");
    }
    if !release_event_is_v1(release) {
        bail!("can only revoke a valid npack protocol v{PROTOCOL_VERSION} release event");
    }
    release
        .verify()
        .context("release event has invalid signature")?;
    let keys = Keys::parse(secret_hex).context("secret key must be hex or nsec")?;
    if keys.public_key() != release.pubkey {
        bail!("revocation signer must match the release publisher");
    }
    let tags = vec![
        Tag::parse(vec!["v".to_owned(), PROTOCOL_VERSION.to_owned()])?,
        Tag::parse(vec!["e".into(), release.id.to_hex()])?,
        Tag::parse(vec![
            String::from("name"),
            tag_value(release, "name").unwrap_or_default().to_owned(),
        ])?,
        Tag::parse(vec![
            String::from("version"),
            tag_value(release, "version").unwrap_or_default().to_owned(),
        ])?,
        Tag::parse(vec![
            String::from("x"),
            tag_value(release, "x").unwrap_or_default().to_owned(),
        ])?,
        Tag::parse(vec![String::from("reason"), reason.to_owned()])?,
    ];
    EventBuilder::new(Kind::Custom(REVOCATION_KIND), reason)
        .tags(tags)
        .custom_created_at(Timestamp::from(created_at))
        .finalize(&keys)
        .map_err(Into::into)
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    let bytes = fs::read(path).with_context(|| format!("reading manifest {}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&bytes).context("parsing JSON manifest")?;
    validate_manifest_metadata(&manifest, true)?;
    Ok(manifest)
}

/// Kinds are lowercase identifiers (`nix-recipe`); `package` is the
/// installable default and is spelled by omitting the tag.
fn validate_artifact_kind(kind: &str) -> Result<()> {
    if kind.is_empty()
        || !kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        bail!("artifact kind must be lowercase letters, digits, or '-'");
    }
    Ok(())
}

fn validate_fork_of(fork: &ForkOf) -> Result<()> {
    if fork.publisher.len() != 64 || !fork.publisher.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("fork-of publisher must be a 64-character hex public key");
    }
    validate_package_name(&fork.name, "fork-of package name")?;
    fork.release
        .parse::<EventId>()
        .context("fork-of release must be a 64-character hex event ID")?;
    Ok(())
}

/// Refuses to install artifacts that are not ordinary packages.
fn ensure_installable_kind(manifest: &Manifest) -> Result<()> {
    match manifest.kind.as_deref() {
        None | Some("package") => Ok(()),
        Some(kind) => bail!(
            "{}/{} is a {kind} artifact, not an installable package; use `npack resolve` to fetch its metadata",
            manifest.publisher,
            manifest.name
        ),
    }
}

fn validate_manifest_metadata(manifest: &Manifest, require_hash: bool) -> Result<()> {
    if manifest.publisher.is_empty() || manifest.name.is_empty() || manifest.version.is_empty() {
        bail!("manifest publisher, name, and version must not be empty");
    }
    for (label, value) in [
        ("publisher", &manifest.publisher),
        ("name", &manifest.name),
        ("version", &manifest.version),
    ] {
        if value.contains('/') || value.contains('\\') || value == "." || value == ".." {
            bail!("manifest {label} must be a single safe path component");
        }
    }
    if manifest.artifact.as_os_str().is_empty()
        || manifest.artifact.is_absolute()
        || manifest.artifact.components().count() != 1
    {
        bail!("manifest artifact must be a single safe filename");
    }
    if require_hash
        && (manifest.sha256.len() != 64 || !manifest.sha256.chars().all(|c| c.is_ascii_hexdigit()))
    {
        bail!("manifest sha256 must be 64 hexadecimal characters");
    }
    if let Some(kind) = &manifest.kind {
        validate_artifact_kind(kind)?;
    }
    if let Some(fork) = &manifest.fork_of {
        validate_fork_of(fork)?;
    }
    validate_dependency_declarations(&manifest.dependencies)?;
    validate_dependency_declarations(&manifest.conflicts)?;
    validate_capability_declarations(&manifest.runtime_requires, "runtime requirement")?;
    validate_capability_declarations(&manifest.provides, "provided capability")?;
    if let Some(repo) = &manifest.repo {
        validate_repo_reference(repo)?;
    }
    if let Some(commit) = &manifest.commit
        && (commit.is_empty() || commit.chars().any(char::is_whitespace))
    {
        bail!("manifest commit must be a non-empty commit identifier");
    }
    validate_app_metadata(&manifest.app)?;
    Ok(())
}

fn is_safe_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
}

const MAX_SUMMARY_CHARS: usize = 140;
const MAX_DESCRIPTION_CHARS: usize = 4000;
const MAX_LICENSE_CHARS: usize = 128;
const MAX_CATEGORIES: usize = 8;
const MAX_CATEGORY_CHARS: usize = 32;
const MAX_SCREENSHOTS: usize = 6;
const MAX_RELEASE_NOTES_CHARS: usize = 2000;
/// A size above this (16 TiB) is treated as garbage and dropped.
const MAX_LISTED_SIZE_BYTES: u64 = 1 << 44;
const MAX_URL_CHARS: usize = 2048;
/// Largest icon `npack publish` will upload and `GetIcon` will fetch.
const MAX_ICON_BYTES: usize = 256 * 1024;

/// An icon published as its own Blossom blob. The hash is signed with the
/// release, so whoever fetches `url` can check the bytes before trusting them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct IconBlob {
    url: String,
    sha256: String,
}

fn is_http_url(value: &str) -> bool {
    value.len() <= MAX_URL_CHARS
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        && Url::parse(value)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

fn is_valid_release_date(value: &str) -> bool {
    value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && value
            .bytes()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
}

/// Cleans text a publisher (a stranger) controls before it is shown: drops
/// control and bidirectional-override characters (newlines are kept only when
/// `multiline`), collapses nothing else, trims, and caps the length.
fn clean_listing_text(text: &str, max_chars: usize, multiline: bool) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            (!c.is_control() || (multiline && *c == '\n'))
                && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(max_chars)
        .collect();
    let cleaned = cleaned.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// The store-listing part of a release: what a software centre shows before
/// anything is installed. Always built through `from_app`, so every value has
/// been cleaned and bounded no matter where it came from.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
struct AppListing {
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    license: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    categories: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    screenshots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<IconBlob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    support_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    download_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_size: Option<u64>,
}

impl AppListing {
    fn from_app(app: &AppMetadata) -> Self {
        Self {
            summary: app
                .summary
                .as_deref()
                .and_then(|text| clean_listing_text(text, MAX_SUMMARY_CHARS, false)),
            description: app
                .description
                .as_deref()
                .and_then(|text| clean_listing_text(text, MAX_DESCRIPTION_CHARS, true)),
            homepage: app.homepage.clone().filter(|url| is_http_url(url)),
            license: app
                .license
                .as_deref()
                .and_then(|text| clean_listing_text(text, MAX_LICENSE_CHARS, false)),
            categories: app
                .categories
                .iter()
                .filter_map(|category| clean_listing_text(category, MAX_CATEGORY_CHARS, false))
                .filter(|category| !category.chars().any(char::is_whitespace))
                .take(MAX_CATEGORIES)
                .collect(),
            screenshots: app
                .screenshots
                .iter()
                .filter(|url| is_http_url(url))
                .take(MAX_SCREENSHOTS)
                .cloned()
                .collect(),
            release_date: app
                .release_date
                .clone()
                .filter(|date| is_valid_release_date(date)),
            icon: app
                .icon_blob
                .clone()
                .filter(|icon| is_http_url(&icon.url) && is_sha256_hex(&icon.sha256)),
            release_notes: app
                .release_notes
                .as_deref()
                .and_then(|text| clean_listing_text(text, MAX_RELEASE_NOTES_CHARS, true)),
            support_url: app.support_url.clone().filter(|url| is_http_url(url)),
            download_size: app.download_size.filter(|size| is_plausible_size(*size)),
            installed_size: app.installed_size.filter(|size| is_plausible_size(*size)),
        }
    }

    /// The listing minus the facts only `npack publish` knows (sizes), so a
    /// manifest written before publishing can be compared with its event.
    fn without_publish_facts(mut self) -> Self {
        self.download_size = None;
        self.installed_size = None;
        self
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The release-event tags carrying this listing.
    fn tags(&self) -> Vec<Vec<String>> {
        let mut tags = Vec::new();
        for (name, value) in [
            ("summary", &self.summary),
            ("description", &self.description),
            ("homepage", &self.homepage),
            ("license", &self.license),
            ("release-date", &self.release_date),
            ("release-notes", &self.release_notes),
            ("support", &self.support_url),
        ] {
            if let Some(value) = value {
                tags.push(vec![name.to_owned(), value.clone()]);
            }
        }
        for category in &self.categories {
            tags.push(vec!["category".into(), category.clone()]);
        }
        for screenshot in &self.screenshots {
            tags.push(vec!["screenshot".into(), screenshot.clone()]);
        }
        if let Some(icon) = &self.icon {
            tags.push(vec!["icon".into(), icon.url.clone(), icon.sha256.clone()]);
        }
        for (name, size) in [
            ("download-size", self.download_size),
            ("installed-size", self.installed_size),
        ] {
            if let Some(size) = size {
                tags.push(vec![name.to_owned(), size.to_string()]);
            }
        }
        tags
    }
}

fn is_plausible_size(size: u64) -> bool {
    size > 0 && size <= MAX_LISTED_SIZE_BYTES
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

const APP_LISTING_TAGS: [&str; 12] = [
    "summary",
    "description",
    "homepage",
    "license",
    "release-date",
    "category",
    "screenshot",
    "icon",
    "release-notes",
    "support",
    "download-size",
    "installed-size",
];

fn event_has_app_tags(event: &Event) -> bool {
    event
        .tags
        .iter()
        .any(|tag| APP_LISTING_TAGS.contains(&tag.kind().to_string().as_str()))
}

/// Reads the store-listing tags of a release event. Lenient by design: a
/// malformed or oversized listing tag in someone else's event is cleaned or
/// dropped, never an error, so it cannot make a release uninstallable.
fn app_metadata_from_event(event: &Event) -> AppMetadata {
    let values = |kind: &str| -> Vec<String> {
        event
            .tags
            .iter()
            .filter(|tag| tag.kind() == kind)
            .filter_map(Tag::content)
            .map(str::to_owned)
            .collect()
    };
    let icon_blob = event
        .tags
        .iter()
        .find(|tag| tag.kind() == "icon")
        .map(|tag| tag.clone().to_vec())
        .filter(|parts| parts.len() == 3)
        .map(|parts| IconBlob {
            url: parts[1].clone(),
            sha256: parts[2].to_ascii_lowercase(),
        });
    let raw = AppMetadata {
        summary: tag_value(event, "summary").map(str::to_owned),
        description: tag_value(event, "description").map(str::to_owned),
        homepage: tag_value(event, "homepage").map(str::to_owned),
        license: tag_value(event, "license").map(str::to_owned),
        categories: values("category"),
        screenshots: values("screenshot"),
        release_date: tag_value(event, "release-date").map(str::to_owned),
        icon_blob,
        release_notes: tag_value(event, "release-notes").map(str::to_owned),
        support_url: tag_value(event, "support").map(str::to_owned),
        download_size: tag_value(event, "download-size").and_then(|v| v.parse().ok()),
        installed_size: tag_value(event, "installed-size").and_then(|v| v.parse().ok()),
        ..AppMetadata::default()
    };
    let listing = AppListing::from_app(&raw);
    AppMetadata {
        summary: listing.summary,
        description: listing.description,
        homepage: listing.homepage,
        license: listing.license,
        categories: listing.categories,
        screenshots: listing.screenshots,
        release_date: listing.release_date,
        icon_blob: listing.icon,
        release_notes: listing.release_notes,
        support_url: listing.support_url,
        download_size: listing.download_size,
        installed_size: listing.installed_size,
        ..AppMetadata::default()
    }
}

/// Identifies an icon's media type from its bytes (never from its name or a
/// server's say-so). Only PNG and SVG are accepted.
fn icon_media_type(bytes: &[u8]) -> Result<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("image/png");
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]);
    let head = text.trim_start_matches('\u{feff}').trim_start();
    if (head.starts_with("<?xml") || head.starts_with("<svg") || head.starts_with("<!--"))
        && text.contains("<svg")
    {
        return Ok("image/svg+xml");
    }
    bail!("icon must be a PNG or SVG image")
}

fn validate_app_metadata(app: &AppMetadata) -> Result<()> {
    validate_install_inputs(&app.install_inputs)?;
    if let Some(icon) = &app.icon
        && !is_safe_relative_path(icon)
    {
        bail!("manifest app.icon must be a package-relative path");
    }
    if let Some(desktop_file) = &app.desktop_file {
        if !is_safe_relative_path(desktop_file) {
            bail!("manifest app.desktop_file must be a package-relative path");
        }
        if desktop_file.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
            bail!("manifest app.desktop_file must have a .desktop extension");
        }
    }
    if let Some(summary) = &app.summary
        && (summary.chars().count() > MAX_SUMMARY_CHARS || summary.chars().any(char::is_control))
    {
        bail!("manifest app.summary must be one line of at most {MAX_SUMMARY_CHARS} characters");
    }
    if let Some(description) = &app.description
        && description.chars().count() > MAX_DESCRIPTION_CHARS
    {
        bail!("manifest app.description must be at most {MAX_DESCRIPTION_CHARS} characters");
    }
    if let Some(license) = &app.license
        && (license.chars().count() > MAX_LICENSE_CHARS || license.chars().any(char::is_control))
    {
        bail!("manifest app.license must be one line of at most {MAX_LICENSE_CHARS} characters");
    }
    if app.categories.len() > MAX_CATEGORIES {
        bail!("manifest app.categories may list at most {MAX_CATEGORIES} entries");
    }
    for category in &app.categories {
        if category.is_empty()
            || category
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            || category.chars().count() > MAX_CATEGORY_CHARS
        {
            bail!(
                "manifest app.categories entries must be non-empty, whitespace-free and at most {MAX_CATEGORY_CHARS} characters"
            );
        }
    }
    if app.screenshots.len() > MAX_SCREENSHOTS {
        bail!("manifest app.screenshots may list at most {MAX_SCREENSHOTS} entries");
    }
    for screenshot in &app.screenshots {
        if !is_http_url(screenshot) {
            bail!("manifest app.screenshots entries must be http(s) URLs");
        }
    }
    if let Some(homepage) = &app.homepage
        && !is_http_url(homepage)
    {
        bail!("manifest app.homepage must be an http(s) URL");
    }
    if let Some(icon) = &app.icon_blob
        && (!is_http_url(&icon.url) || !is_sha256_hex(&icon.sha256))
    {
        bail!("manifest app.icon_blob must have an http(s) URL and a SHA-256");
    }
    if let Some(notes) = &app.release_notes
        && notes.chars().count() > MAX_RELEASE_NOTES_CHARS
    {
        bail!("manifest app.release_notes must be at most {MAX_RELEASE_NOTES_CHARS} characters");
    }
    if let Some(support) = &app.support_url
        && !is_http_url(support)
    {
        bail!("manifest app.support_url must be an http(s) URL");
    }
    if let Some(release_date) = &app.release_date
        && !is_valid_release_date(release_date)
    {
        bail!("manifest app.release_date must be a YYYY-MM-DD date");
    }
    Ok(())
}

fn validate_install_inputs(inputs: &[InstallInput]) -> Result<()> {
    let mut identifiers = HashSet::new();
    for input in inputs {
        let valid_token = |value: &str| {
            !value.is_empty()
                && value.chars().all(|character| {
                    character.is_ascii_alphanumeric()
                        || matches!(character, '.' | '_' | '-' | '/' | ':')
                })
        };
        if !valid_token(&input.id) || !identifiers.insert(&input.id) {
            bail!(
                "invalid or duplicate install input identifier: {}",
                input.id
            );
        }
        if !valid_token(&input.value_type) || !input.value_type.contains(':') {
            bail!(
                "install input type must be a namespaced identifier: {}",
                input.value_type
            );
        }
        if let Some(description) = &input.description
            && description.chars().any(char::is_control)
        {
            bail!("install input description contains control characters");
        }
    }
    Ok(())
}

fn validate_install_values(
    inputs: &[InstallInput],
    values: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    validate_install_inputs(inputs)?;
    for name in values.keys() {
        if !inputs.iter().any(|input| input.id == *name) {
            bail!("unexpected install value: {name}");
        }
    }
    for input in inputs {
        if input.required && !values.contains_key(&input.id) {
            bail!("missing required install value: {}", input.id);
        }
    }
    Ok(())
}

/// Validates the freedesktop.org Desktop Entry syntax required by AppStream's
/// `launchable` linkage: a `[Desktop Entry]` group with `Type` and `Name`,
/// plus `Exec` when `Type=Application` (see
/// <https://specifications.freedesktop.org/desktop-entry-spec/latest/>).
fn validate_desktop_file(contents: &str) -> Result<()> {
    let mut lines = contents.lines();
    let first_group = lines
        .by_ref()
        .find(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
    if first_group.map(str::trim) != Some("[Desktop Entry]") {
        bail!("desktop file must start with a [Desktop Entry] group");
    }
    let mut entry_type = None;
    let mut name = None;
    let mut exec = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            bail!("desktop file line is not a comment, group header, or key=value pair: {trimmed}");
        };
        match key.trim() {
            "Type" => entry_type = Some(value.trim()),
            "Name" => name = Some(value.trim()),
            "Exec" => exec = Some(value.trim()),
            _ => {}
        }
    }
    let entry_type = entry_type.context("desktop file must declare Type")?;
    if !matches!(entry_type, "Application" | "Link" | "Directory") {
        bail!("desktop file Type must be Application, Link, or Directory, got {entry_type}");
    }
    if name.is_none_or(str::is_empty) {
        bail!("desktop file must declare a non-empty Name");
    }
    if entry_type == "Application" && exec.is_none_or(str::is_empty) {
        bail!("desktop file with Type=Application must declare a non-empty Exec");
    }
    Ok(())
}

fn load_embedded_manifest(archive_path: &Path) -> Result<Manifest> {
    let file = fs::File::open(archive_path)
        .with_context(|| format!("reading package {}", archive_path.display()))?;
    let decoder = zstd::Decoder::new(file).context("opening .npk zstd stream")?;
    let mut archive = tar::Archive::new(decoder);
    let mut manifest = None;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == Path::new(".npack/manifest.json") {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            manifest = Some(
                serde_json::from_slice::<Manifest>(&bytes)
                    .context("parsing embedded .npack/manifest.json")?,
            );
            break;
        }
    }
    let mut manifest = manifest.context(".npk does not contain .npack/manifest.json")?;
    manifest.artifact = archive_path
        .file_name()
        .context("package path has no filename")?
        .into();
    manifest.sha256 = hash_file(archive_path)?;
    validate_manifest_metadata(&manifest, true)?;
    Ok(manifest)
}

fn validate_repo_reference(repo: &str) -> Result<()> {
    let mut parts = repo.splitn(3, ':');
    let kind = parts.next();
    let publisher = parts.next();
    let identifier = parts.next();
    if kind != Some("30617") {
        bail!("manifest repo must be a NIP-34 kind:30617 address");
    }
    let publisher = publisher.context("manifest repo is missing its publisher")?;
    PublicKey::parse(publisher).context("manifest repo publisher is not a valid Nostr key")?;
    let identifier = identifier.context("manifest repo is missing its identifier")?;
    validate_package_name(identifier, "manifest repo identifier")?;
    Ok(())
}

fn validate_package_name(name: &str, label: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        bail!("{label} must be a single safe path component");
    }
    Ok(())
}

fn validate_dependency_declarations(dependencies: &[Dependency]) -> Result<()> {
    for dependency in dependencies {
        validate_package_name(&dependency.name, "dependency name")?;
        if let Some(publisher) = &dependency.publisher
            && (publisher.is_empty()
                || publisher.contains('/')
                || publisher.contains('\\')
                || publisher == "."
                || publisher == "..")
        {
            bail!("dependency publisher must be a single safe path component");
        }
        VersionReq::parse(&dependency.requirement).with_context(|| {
            format!(
                "invalid dependency version requirement for {}: {}",
                dependency.name, dependency.requirement
            )
        })?;
    }
    Ok(())
}

fn validate_capability_declarations(capabilities: &[String], label: &str) -> Result<()> {
    for capability in capabilities {
        if capability.trim().is_empty() || capability.chars().any(char::is_control) {
            bail!("{label} must not be empty or contain control characters");
        }
    }
    Ok(())
}

fn artifact_path(manifest: &Manifest, manifest_path: &Path) -> PathBuf {
    manifest_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&manifest.artifact)
}

fn hash_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading artifact {}", path.display()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn verify_manifest(manifest: &Manifest, manifest_path: &Path) -> Result<()> {
    let artifact = artifact_path(manifest, manifest_path);
    let actual = hash_file(&artifact)?;
    if actual != manifest.sha256.to_ascii_lowercase() {
        bail!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            artifact.display(),
            manifest.sha256,
            actual
        );
    }
    if let Some(required) = elf_libraries(&artifact)? {
        for library in required {
            if !manifest
                .runtime_requires
                .iter()
                .any(|declared| declared == &library)
            {
                bail!("ELF dependency {library} is not declared in runtime_requires");
            }
        }
    }
    Ok(())
}

fn elf_libraries(path: &Path) -> Result<Option<Vec<String>>> {
    let bytes = fs::read(path)?;
    if !bytes.starts_with(b"\x7fELF") {
        return Ok(None);
    }
    match Object::parse(&bytes).context("parsing executable")? {
        Object::Elf(elf) => Ok(Some(
            elf.libraries
                .iter()
                .map(|library| (*library).into())
                .collect(),
        )),
        _ => Ok(None),
    }
}

fn default_store() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("npack")
}

fn config_file_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("npack/config.toml"))
}

fn load_config() -> Result<Config> {
    load_config_from(config_file_path().as_deref())
}

/// Loads the config at `path` (or an empty one when the file or directory is
/// missing), then fills in the built-in relays / Blossom servers for any list
/// the user left empty.
fn load_config_from(path: Option<&Path>) -> Result<Config> {
    let mut config = match path {
        Some(path) if path.exists() => {
            let contents = fs::read_to_string(path)
                .with_context(|| format!("reading npack config {}", path.display()))?;
            toml::from_str(&contents)
                .with_context(|| format!("parsing npack config {}", path.display()))?
        }
        _ => Config {
            first_run: true,
            ..Config::default()
        },
    };
    config.apply_defaults();
    Ok(config)
}

impl Config {
    fn apply_defaults(&mut self) {
        if self.network.relays.is_empty() {
            self.network.relays = DEFAULT_RELAYS
                .iter()
                .map(|relay| (*relay).to_owned())
                .collect();
            self.relays_defaulted = true;
        }
        if self.storage.blossom.is_empty() {
            self.storage.blossom = DEFAULT_BLOSSOM_SERVERS
                .iter()
                .map(|server| (*server).to_owned())
                .collect();
            self.blossom_defaulted = true;
        }
    }
}

/// Read-modify-writes the config file as a generic TOML table so keys npack
/// does not know about survive (comments do not). Refuses to touch a file
/// that does not parse, rather than overwriting what the user wrote. The new
/// contents are written to a sibling temp file and renamed into place.
fn update_config_file(path: &Path, edit: impl FnOnce(&mut toml::Table)) -> Result<()> {
    let mut table = if path.exists() {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("reading npack config {}", path.display()))?;
        toml::from_str::<toml::Table>(&contents)
            .with_context(|| format!("parsing npack config {}", path.display()))?
    } else {
        toml::Table::new()
    };
    edit(&mut table);
    let rendered = toml::to_string_pretty(&table).context("serializing npack config")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let temporary = path.with_extension("toml.tmp");
    fs::write(&temporary, rendered).with_context(|| format!("writing {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

fn config_modified(path: Option<&Path>) -> Option<std::time::SystemTime> {
    fs::metadata(path?).and_then(|meta| meta.modified()).ok()
}

fn config_section<'a>(table: &'a mut toml::Table, name: &str) -> &'a mut toml::Table {
    let entry = table
        .entry(name.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if !entry.is_table() {
        *entry = toml::Value::Table(toml::Table::new());
    }
    entry.as_table_mut().expect("section was just made a table")
}

fn string_array(values: &[String]) -> toml::Value {
    toml::Value::Array(values.iter().cloned().map(toml::Value::String).collect())
}

/// Merges CLI-supplied relays with `[network].relays`, normalizing and
/// deduplicating, without requiring the result be non-empty -- for callers
/// like `npack search`'s default (catalogue-only) path that don't need a
/// relay at all. `configured_relays` below adds that requirement back for
/// callers that always need to reach a relay.
fn normalize_relays(cli_relays: Vec<String>, config: &Config) -> Vec<String> {
    let relays = if cli_relays.is_empty() {
        config.network.relays.clone()
    } else {
        cli_relays
    };
    let mut relays = relays
        .into_iter()
        .map(|relay| relay.trim().trim_end_matches('/').to_owned())
        .filter(|relay| !relay.is_empty())
        .collect::<Vec<_>>();
    relays.sort();
    relays.dedup();
    relays
}

fn configured_relays(cli_relays: Vec<String>, config: &Config) -> Result<Vec<String>> {
    let relays = normalize_relays(cli_relays, config);
    if relays.is_empty() {
        bail!("no relays configured; pass --relay or configure [network].relays");
    }
    Ok(relays)
}

/// Blossom servers `publish` uploads the artifact to. When the artifact is
/// already hosted (`--artifact-url`) and no server was named on the command line
/// or in the config file, the built-in default servers are not used: uploading to
/// them would be unwanted, and a large artifact is rejected by them anyway.
fn publish_servers(
    cli_servers: Vec<String>,
    artifact_urls: &[String],
    config: &Config,
) -> Vec<String> {
    if cli_servers.is_empty() && !artifact_urls.is_empty() && config.blossom_defaulted {
        return Vec::new();
    }
    configured_servers(cli_servers, config).unwrap_or_default()
}

fn configured_servers(cli_servers: Vec<String>, config: &Config) -> Result<Vec<String>> {
    let mut servers = if cli_servers.is_empty() {
        config.storage.blossom.clone()
    } else {
        cli_servers
    }
    .into_iter()
    .map(|server| server.trim().trim_end_matches('/').to_owned())
    .filter(|server| !server.is_empty())
    .collect::<Vec<_>>();
    servers.sort();
    servers.dedup();
    if servers.is_empty() {
        bail!("no Blossom servers configured; pass --server or configure [storage].blossom");
    }
    Ok(servers)
}

fn configured_publishers(cli_publishers: Vec<String>, config: &Config) -> Result<Vec<String>> {
    let publishers = if cli_publishers.is_empty() {
        config.trust.publishers.clone()
    } else {
        cli_publishers
    };
    publishers
        .iter()
        .map(|publisher| {
            PublicKey::parse(publisher)
                .map(|key| key.to_hex())
                .with_context(|| format!("invalid trusted publisher key: {publisher}"))
        })
        .collect()
}

fn normalize_publisher_reference(publisher: &str) -> String {
    PublicKey::parse(publisher)
        .map(|key| key.to_hex())
        .unwrap_or_else(|_| publisher.to_owned())
}

fn display_publisher(publisher: &str) -> String {
    PublicKey::parse(publisher)
        .map(|key| {
            key.to_bech32()
                .expect("public key bech32 encoding is infallible")
        })
        .unwrap_or_else(|_| publisher.to_owned())
}

fn display_package_reference(package: &str) -> String {
    package
        .split_once('/')
        .map(|(publisher, name)| format!("{}/{}", display_publisher(publisher), name))
        .unwrap_or_else(|| package.to_owned())
}

fn installed_package_reference(package: &InstalledPackage) -> String {
    format!("{}/{}", display_publisher(&package.publisher), package.name)
}

fn default_system_store() -> PathBuf {
    PathBuf::from("/var/lib/npack")
}

fn install_paths(store: Option<&Path>, user: bool) -> (PathBuf, PathBuf) {
    if let Some(store) = store {
        return (store.to_path_buf(), store.join("packages"));
    }
    if user {
        let state = default_store();
        let prefix = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local");
        (state, prefix)
    } else {
        (default_system_store(), PathBuf::from("/"))
    }
}

#[cfg(test)]
fn install(
    manifest: &Manifest,
    manifest_path: &Path,
    store: Option<&Path>,
) -> Result<InstalledPackage> {
    install_with_capabilities(manifest, manifest_path, store, false, &[])
}

fn install_with_capabilities(
    manifest: &Manifest,
    manifest_path: &Path,
    store: Option<&Path>,
    user: bool,
    allowed_capabilities: &[String],
) -> Result<InstalledPackage> {
    install_with_capabilities_at(
        manifest,
        manifest_path,
        store,
        None,
        user,
        allowed_capabilities,
    )
}

fn store_lock_path(root: &Path) -> PathBuf {
    root.join("npack.lock")
}

fn transaction_journal_path(root: &Path) -> PathBuf {
    root.join("transaction.json")
}

fn installed_json_backup_path(root: &Path) -> PathBuf {
    root.join("installed.json.bak")
}

fn process_is_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[derive(Serialize, Deserialize)]
struct TransactionJournal {
    pid: u32,
    operation: String,
    package: String,
    package_dir: PathBuf,
    package_dir_pre_existed: bool,
}

/// Restores `installed.json` from its pre-transaction backup and, for a
/// transaction that created a brand-new package directory, removes it.
/// Removal itself is not undone: rolling that back would require backing up
/// every file before deleting it, so an interrupted `remove` only recovers
/// `installed.json` consistency, not deleted files.
fn rollback_transaction(root: &Path, journal_path: &Path, backup_path: &Path) -> Result<()> {
    if let Ok(bytes) = fs::read(journal_path)
        && let Ok(journal) = serde_json::from_slice::<TransactionJournal>(&bytes)
    {
        if backup_path.exists() {
            fs::copy(backup_path, root.join("installed.json"))?;
        } else {
            let _ = fs::remove_file(root.join("installed.json"));
        }
        if !journal.package_dir_pre_existed && journal.package_dir.exists() {
            fs::remove_dir_all(&journal.package_dir)?;
        }
    }
    let _ = fs::remove_file(journal_path);
    let _ = fs::remove_file(backup_path);
    Ok(())
}

/// Acquires the exclusive per-store lock, first detecting and recovering a
/// transaction abandoned by a process that no longer exists (an interrupted
/// install or remove, e.g. from a crash or `kill -9`).
fn acquire_store_lock(root: &Path) -> Result<PathBuf> {
    fs::create_dir_all(root)?;
    let lock_path = store_lock_path(root);
    match fs::read_to_string(&lock_path) {
        Ok(contents) => {
            let pid: u32 = contents.trim().parse().unwrap_or(0);
            if pid != 0 && process_is_alive(pid) {
                bail!("another npack operation is already in progress (pid {pid})");
            }
            eprintln!("recovering from an interrupted npack operation (stale lock, pid {pid})");
            rollback_transaction(
                root,
                &transaction_journal_path(root),
                &installed_json_backup_path(root),
            )?;
            match fs::remove_file(&lock_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            bail!("another npack operation is already in progress");
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("acquiring npack store lock at {}", lock_path.display()));
        }
    };
    write!(file, "{}", std::process::id())?;
    Ok(lock_path)
}

/// An in-progress mutation of a package store: holds the exclusive store
/// lock and a journal that can undo `installed.json` (and a freshly created
/// package directory) if the transaction is dropped without `commit()`,
/// whether from an early `?` return or the process being killed outright.
struct StoreTransaction {
    root: PathBuf,
    lock_path: PathBuf,
    journal_path: PathBuf,
    backup_path: PathBuf,
    committed: bool,
}

impl StoreTransaction {
    fn begin(root: &Path, operation: &str, package: &str, package_dir: &Path) -> Result<Self> {
        let lock_path = acquire_store_lock(root)?;
        let journal_path = transaction_journal_path(root);
        let backup_path = installed_json_backup_path(root);
        let installed_path = root.join("installed.json");
        if installed_path.exists() {
            fs::copy(&installed_path, &backup_path)?;
        } else {
            let _ = fs::remove_file(&backup_path);
        }
        let journal = TransactionJournal {
            pid: std::process::id(),
            operation: operation.to_owned(),
            package: package.to_owned(),
            package_dir: package_dir.to_path_buf(),
            package_dir_pre_existed: package_dir.exists(),
        };
        fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;
        Ok(Self {
            root: root.to_path_buf(),
            lock_path,
            journal_path,
            backup_path,
            committed: false,
        })
    }

    fn commit(mut self) -> Result<()> {
        self.committed = true;
        let _ = fs::remove_file(&self.journal_path);
        let _ = fs::remove_file(&self.backup_path);
        Ok(())
    }
}

impl Drop for StoreTransaction {
    fn drop(&mut self) {
        if !self.committed {
            let _ = rollback_transaction(&self.root, &self.journal_path, &self.backup_path);
        }
        let _ = fs::remove_file(&self.lock_path);
    }
}

fn install_with_capabilities_at(
    manifest: &Manifest,
    manifest_path: &Path,
    store: Option<&Path>,
    prefix_override: Option<&Path>,
    user: bool,
    allowed_capabilities: &[String],
) -> Result<InstalledPackage> {
    install_with_history_at(
        manifest,
        manifest_path,
        store,
        prefix_override,
        user,
        allowed_capabilities,
        None,
    )
}

/// Installs a package and records the change in the store's history.
/// `action` overrides the recorded action (a rollback is not "downgrade").
fn install_with_history_at(
    manifest: &Manifest,
    manifest_path: &Path,
    store: Option<&Path>,
    prefix_override: Option<&Path>,
    user: bool,
    allowed_capabilities: &[String],
    action: Option<&str>,
) -> Result<InstalledPackage> {
    ensure_installable_kind(manifest)?;
    let (root, default_prefix) = install_paths(store, user);
    let prefix = prefix_override.unwrap_or(&default_prefix);
    ensure_dependencies_available(manifest, &root)?;
    let package_dir = root
        .join("packages")
        .join(&manifest.publisher)
        .join(&manifest.name)
        .join(&manifest.version);
    let transaction = StoreTransaction::begin(
        &root,
        "install",
        &format!("{}/{}", manifest.publisher, manifest.name),
        &package_dir,
    )?;
    // Read under the store lock so the "from" version cannot be stale.
    let previous = installed_packages(Some(&root))?
        .into_iter()
        .find(|package| package.publisher == manifest.publisher && package.name == manifest.name)
        .map(|package| HistoryVersion {
            version: package.version,
            sha256: package.sha256,
        });
    let installed = install_locked(
        manifest,
        manifest_path,
        &root,
        prefix,
        &package_dir,
        user,
        allowed_capabilities,
    )?;
    transaction.commit()?;
    refresh_desktop_caches(prefix);
    let to = HistoryVersion {
        version: installed.version.clone(),
        sha256: installed.sha256.clone(),
    };
    append_history(
        &root,
        &HistoryEntry {
            at: now_unix(),
            action: action
                .unwrap_or_else(|| history_action(previous.as_ref(), &to))
                .to_owned(),
            publisher: installed.publisher.clone(),
            name: installed.name.clone(),
            from: previous,
            to: Some(to),
        },
    );
    Ok(installed)
}

fn install_locked(
    manifest: &Manifest,
    manifest_path: &Path,
    root: &Path,
    prefix: &Path,
    package_dir: &Path,
    user: bool,
    allowed_capabilities: &[String],
) -> Result<InstalledPackage> {
    if is_nixos() && !user && manifest.format == "npk" {
        bail!(
            "system-wide .npk installs into `/` are not supported on NixOS because `/nix/store` and `/usr` are immutable; use `--user`, an AppImage/Flatpak release, or `npack resolve` with a `nix-recipe`"
        );
    }
    fs::create_dir_all(package_dir)
        .with_context(|| format!("creating {}", package_dir.display()))?;
    let destination = package_dir.join(
        manifest
            .artifact
            .file_name()
            .context("artifact must have a filename")?,
    );
    fs::copy(artifact_path(manifest, manifest_path), &destination)
        .context("copying verified artifact")?;
    let existing_packages = installed_packages(Some(root))?;
    if manifest.format == "npk" {
        let payload_paths = npk_entry_paths(&destination)?
            .into_iter()
            .map(|path| prefix.join(path))
            .collect::<Vec<_>>();
        ensure_install_paths_available(
            &payload_paths,
            &existing_packages,
            &manifest.publisher,
            &manifest.name,
            &manifest.version,
        )?;
    }
    validate_post_install_actions(&manifest.post_install, allowed_capabilities, user)?;
    let files = match manifest.format.as_str() {
        "npk" => {
            let staging = package_dir.join("payload");
            if staging.exists() {
                fs::remove_dir_all(&staging)?;
            }
            extract_npk(&destination, &staging)?;
            // Fill in {{prefix}} in the files the package lists as templates,
            // before anything is copied into the prefix.
            templates::apply_to_staging(&staging, prefix)?;
            install_staged_npk(&staging, prefix, &npk_entry_paths(&destination)?)?
        }
        "appimage" => {
            let runner = find_appimage_runner(&std::env::var("PATH").unwrap_or_default());
            install_staged_appimage(&destination, prefix, manifest, runner.as_deref())?
        }
        "flatpak" => install_staged_flatpak(&destination, &manifest.name, user)?,
        "nsite" => {
            let nsite_staging = manifest_path
                .parent()
                .map(|p| p.join("nsite-files"))
                .unwrap_or_else(|| package_dir.join("nsite-files"));
            install_staged_nsite(&nsite_staging, &destination, prefix, &manifest.name)?
        }
        _ => vec![destination.clone()],
    };
    let mut files = files;
    files.extend(run_post_install(
        &manifest.post_install,
        prefix,
        user,
        allowed_capabilities,
        &manifest.publisher,
        &manifest.name,
        &manifest.version,
    )?);
    let installed = InstalledPackage {
        publisher: manifest.publisher.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        sha256: manifest.sha256.to_ascii_lowercase(),
        artifact: destination,
        format: manifest.format.clone(),
        app_id: (manifest.format == "flatpak"
            || manifest.format == "appimage"
            || manifest.format == "nsite")
            .then(|| manifest.name.clone()),
        dependencies: manifest.dependencies.clone(),
        conflicts: manifest.conflicts.clone(),
        files,
        runtime_requires: manifest.runtime_requires.clone(),
        provides: manifest.provides.clone(),
    };
    remove_stale_files(&existing_packages, &installed)?;
    let mut packages = existing_packages;
    packages.retain(|p| !(p.publisher == installed.publisher && p.name == installed.name));
    packages.push(installed.clone());
    fs::create_dir_all(root)?;
    fs::write(
        root.join("installed.json"),
        serde_json::to_vec_pretty(&packages)?,
    )?;
    Ok(installed)
}

fn remove_stale_files(existing: &[InstalledPackage], replacement: &InstalledPackage) -> Result<()> {
    let previous_files = existing
        .iter()
        .filter(|package| {
            package.publisher == replacement.publisher && package.name == replacement.name
        })
        .flat_map(|package| package.files.iter())
        .cloned()
        .collect::<HashSet<_>>();
    if previous_files.is_empty() {
        return Ok(());
    }
    for file in previous_files {
        if replacement
            .files
            .iter()
            .any(|replacement_file| replacement_file == &file)
        {
            continue;
        }
        let owned_by_other_package = existing.iter().any(|package| {
            !(package.publisher == replacement.publisher && package.name == replacement.name)
                && package.files.iter().any(|other_file| other_file == &file)
        });
        if owned_by_other_package {
            continue;
        }
        if file.is_file()
            || fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            fs::remove_file(&file)?;
        }
    }
    Ok(())
}

fn run_post_install(
    actions: &[PostInstallAction],
    prefix: &Path,
    user: bool,
    allowed_capabilities: &[String],
    publisher: &str,
    name: &str,
    version: &str,
) -> Result<Vec<PathBuf>> {
    validate_post_install_actions(actions, allowed_capabilities, user)?;
    let mut created = Vec::new();
    let mut created_directories = Vec::new();
    let mut file_backups: Vec<FileBackup> = Vec::new();
    for action in actions {
        let result = (|| -> Result<()> {
            match action.action.as_str() {
                "create-directory" => {
                    let destination = prefix.join(&action.path);
                    if !destination.exists() {
                        fs::create_dir_all(&destination)?;
                        created_directories.push(destination);
                    }
                }
                "compile-schemas" | "update-mime-database" => {
                    let directory = prefix.join(&action.path);
                    let (program, cache_name) = if action.action == "compile-schemas" {
                        ("glib-compile-schemas", "gschemas.compiled")
                    } else {
                        ("update-mime-database", "mime.cache")
                    };
                    let cache = directory.join(cache_name);
                    // Record the cache before running the tool so a failure
                    // halfway through restores (or removes) it too. It is a
                    // shared cache, not a package-owned file, so it is not
                    // added to `created`: uninstalling the package leaves the
                    // cache for the other packages that read it.
                    let backup = backup_post_install_file(&cache)?;
                    file_backups.push((cache, backup));
                    run_post_install_tool(program, &directory)?;
                }
                "run-script" => {
                    run_post_install_script(&action.path, prefix, publisher, name, version)?;
                }
                "register-service" => {
                    let source = prefix.join(&action.path);
                    if source.extension().and_then(|extension| extension.to_str())
                        != Some("service")
                    {
                        bail!("register-service requires a .service file");
                    }
                    let destination = if user {
                        dirs::config_dir()
                            .context("cannot determine user config directory")?
                            .join("systemd/user")
                    } else {
                        PathBuf::from("/etc/systemd/system")
                    }
                    .join(source.file_name().context("service path has no filename")?);
                    fs::create_dir_all(destination.parent().unwrap())?;
                    file_backups
                        .push((destination.clone(), backup_post_install_file(&destination)?));
                    atomic_copy_service(&source, &destination)?;
                    created.push(destination);
                }
                _ => bail!("unsupported post-install action: {}", action.action),
            }
            Ok(())
        })();
        if let Err(error) = result {
            rollback_post_install(&created, &created_directories, &file_backups)?;
            return Err(error);
        }
    }
    Ok(created)
}

/// Reads a file a post-install action may replace. `None` means it did not
/// exist, so rollback removes whatever the action wrote.
fn backup_post_install_file(path: &Path) -> Result<Option<(Vec<u8>, fs::Permissions)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            Ok(Some((fs::read(path)?, metadata.permissions())))
        }
        Ok(_) => bail!(
            "post-install path is not a regular file: {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn run_post_install_tool(program: &str, directory: &Path) -> Result<()> {
    if !directory.is_dir() {
        bail!(
            "{program} directory does not exist: {}",
            directory.display()
        );
    }
    let status = std::process::Command::new(program)
        .arg(directory)
        .status()
        .with_context(|| format!("running {program} (is it installed?)"))?;
    if !status.success() {
        bail!("{program} failed for {}: {status}", directory.display());
    }
    Ok(())
}

/// Runs a signed package's `run-script` action. The script is looked up inside
/// the install prefix, must be a regular executable file, and runs as the
/// invoking user (run-script is refused for system installs). It is intentionally
/// not sandboxed: the explicit `post-install-script` capability is the consent,
/// and side effects outside the install prefix are not rolled back if it fails.
fn run_post_install_script(
    relative: &Path,
    prefix: &Path,
    publisher: &str,
    name: &str,
    version: &str,
) -> Result<()> {
    let prefix = prefix
        .canonicalize()
        .with_context(|| format!("resolving install prefix {}", prefix.display()))?;
    let script = prefix
        .join(relative)
        .canonicalize()
        .with_context(|| format!("resolving post-install script {}", relative.display()))?;
    if !script.starts_with(&prefix) {
        bail!(
            "post-install script escapes the install prefix: {}",
            relative.display()
        );
    }
    let metadata = fs::metadata(&script)
        .with_context(|| format!("reading post-install script {}", script.display()))?;
    if !metadata.is_file() {
        bail!(
            "post-install script is not a regular file: {}",
            relative.display()
        );
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        bail!(
            "post-install script is not executable: {}",
            relative.display()
        );
    }

    let mut command = std::process::Command::new(&script);
    command.current_dir(&prefix);
    command.env("NPACK_PREFIX", &prefix);
    command.env("NPACK_PUBLISHER", publisher);
    command.env("NPACK_PACKAGE_NAME", name);
    command.env("NPACK_VERSION", version);
    command.env("NPACK_USER_INSTALL", "1");
    if let Some(directory) = script.parent() {
        command.env("NPACK_SCRIPT_DIR", directory);
    }
    command.stdin(std::process::Stdio::null());

    let mut child = command
        .spawn()
        .with_context(|| format!("running post-install script {}", relative.display()))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    bail!(
                        "post-install script {} failed: {status}",
                        relative.display()
                    );
                }
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => return Err(error.into()),
        }
        if started.elapsed() > Duration::from_secs(POST_INSTALL_SCRIPT_TIMEOUT_SECS) {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "post-install script {} timed out after {}s",
                relative.display(),
                POST_INSTALL_SCRIPT_TIMEOUT_SECS
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn atomic_copy_service(source: &Path, destination: &Path) -> Result<()> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary =
        destination.with_extension(format!("service.npack-{}-{}", std::process::id(), nonce));
    let result = (|| -> Result<()> {
        fs::copy(source, &temporary)?;
        fs::rename(&temporary, destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn rollback_post_install(
    created: &[PathBuf],
    created_directories: &[PathBuf],
    file_backups: &[FileBackup],
) -> Result<()> {
    for path in created.iter().rev() {
        if path.exists() || fs::symlink_metadata(path).is_ok() {
            fs::remove_file(path)?;
        }
    }
    for (path, backup) in file_backups.iter().rev() {
        match backup {
            Some((contents, permissions)) => {
                fs::write(path, contents)?;
                fs::set_permissions(path, permissions.clone())?;
            }
            None => {
                if path.exists() || fs::symlink_metadata(path).is_ok() {
                    fs::remove_file(path)?;
                }
            }
        }
    }
    for directory in created_directories.iter().rev() {
        match fs::remove_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn validate_post_install_actions(
    actions: &[PostInstallAction],
    allowed_capabilities: &[String],
    user: bool,
) -> Result<()> {
    let mut script_actions = 0;
    for action in actions {
        let capability = match action.action.as_str() {
            // Package-local actions write only under the install prefix.
            "create-directory" | "compile-schemas" | "update-mime-database" => None,
            "register-service" => Some("service-manager"),
            "run-script" => {
                script_actions += 1;
                Some("post-install-script")
            }
            other => bail!("unsupported post-install action: {other}"),
        };
        if action.action == "run-script" && !user {
            bail!("post-install scripts require a user install (--user)");
        }
        if let Some(capability) = capability
            && !allowed_capabilities
                .iter()
                .any(|allowed| allowed == capability)
        {
            bail!("post-install action requires capability: {capability}");
        }
        if action.path.as_os_str().is_empty()
            || action.path.is_absolute()
            || action
                .path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            bail!("unsafe post-install path: {}", action.path.display());
        }
        if action.action == "register-service"
            && action
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("service")
        {
            bail!("register-service requires a .service file");
        }
    }
    if script_actions > POST_INSTALL_SCRIPT_LIMIT {
        bail!("at most {POST_INSTALL_SCRIPT_LIMIT} run-script actions are allowed per package");
    }
    Ok(())
}

/// A symlink target is safe when it stays inside the archive root once
/// resolved against the symlink's own directory. npm's `node_modules/.bin`
/// shims are exactly this shape (`../acorn/bin/acorn`), while an absolute
/// target or one that climbs above the root must be rejected.
fn symlink_target_escapes(link_path: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return true;
    }
    let mut resolved: PathBuf = link_path.parent().unwrap_or(Path::new("")).to_path_buf();
    for component in target.components() {
        match component {
            std::path::Component::ParentDir => {
                if !resolved.pop() {
                    return true;
                }
            }
            std::path::Component::CurDir => {}
            other => resolved.push(other.as_os_str()),
        }
    }
    false
}

fn npk_entry_paths(archive_path: &Path) -> Result<Vec<PathBuf>> {
    let file = fs::File::open(archive_path)?;
    let decoder = zstd::Decoder::new(file)?;
    let mut archive = tar::Archive::new(decoder);
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let relative = entry.path()?.into_owned();
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            bail!("unsafe path in .npk archive: {}", relative.display());
        }
        if !seen.insert(relative.clone()) {
            bail!("duplicate path in .npk archive: {}", relative.display());
        }
        if relative == Path::new(".npack") || relative.starts_with(".npack/") {
            continue;
        }
        if entry.header().entry_type().is_symlink() {
            let target = entry.link_name()?.context("symlink entry has no target")?;
            if symlink_target_escapes(&relative, &target) {
                bail!(
                    "unsafe symlink target in .npk archive: {}",
                    target.display()
                );
            }
        }
        paths.push(relative);
    }
    Ok(paths)
}

fn is_nixos_at(etc_nixos: &Path, path_env: &str) -> bool {
    etc_nixos.exists() || find_in_path("nixos-version", path_env).is_some()
}

fn is_nixos() -> bool {
    is_nixos_at(
        Path::new("/etc/NIXOS"),
        &std::env::var("PATH").unwrap_or_default(),
    )
}

fn find_appimage_runner(path_env: &str) -> Option<PathBuf> {
    find_in_path("appimage-run", path_env)
}

fn sanitize_appimage_id(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() {
        "appimage".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn install_staged_appimage(
    artifact: &Path,
    prefix: &Path,
    manifest: &Manifest,
    appimage_runner: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let safe_id = sanitize_appimage_id(&manifest.name);
    let bin_name = manifest
        .name
        .rsplit('.')
        .next()
        .map(sanitize_appimage_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| safe_id.clone())
        .to_ascii_lowercase();

    let appimages_dir = prefix.join("share/npack/appimages");
    let bin_dir = prefix.join("bin");
    let apps_dir = prefix.join("share/applications");
    fs::create_dir_all(&appimages_dir)?;
    fs::create_dir_all(&bin_dir)?;
    fs::create_dir_all(&apps_dir)?;

    let appimage_dest = appimages_dir.join(format!("{safe_id}.AppImage"));
    fs::copy(artifact, &appimage_dest)
        .with_context(|| format!("installing AppImage to {}", appimage_dest.display()))?;
    fs::set_permissions(&appimage_dest, fs::Permissions::from_mode(0o755))?;

    let wrapper_path = bin_dir.join(&bin_name);
    let escaped_dest = appimage_dest.to_string_lossy().replace('\'', "'\\''");
    let wrapper_body = if let Some(runner) = appimage_runner {
        let escaped_runner = runner.to_string_lossy().replace('\'', "'\\''");
        format!("#!/bin/sh\nexec '{escaped_runner}' '{escaped_dest}' \"$@\"\n")
    } else {
        format!("#!/bin/sh\nexec '{escaped_dest}' \"$@\"\n")
    };
    fs::write(&wrapper_path, wrapper_body)?;
    fs::set_permissions(&wrapper_path, fs::Permissions::from_mode(0o755))?;

    let desktop_path = apps_dir.join(format!("{safe_id}.desktop"));
    let summary = manifest
        .app
        .summary
        .as_deref()
        .unwrap_or(&manifest.name)
        .replace(['\n', '\r'], " ");
    let categories = if manifest.app.categories.is_empty() {
        String::new()
    } else {
        format!("Categories={};\n", manifest.app.categories.join(";"))
    };
    let desktop_body = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nComment={summary}\nExec=\"{exec}\" %U\nTerminal=false\n{categories}",
        name = manifest.name.replace(['\n', '\r'], " "),
        exec = wrapper_path.display(),
    );
    fs::write(&desktop_path, desktop_body)?;
    fs::set_permissions(&desktop_path, fs::Permissions::from_mode(0o644))?;

    Ok(vec![appimage_dest, wrapper_path, desktop_path])
}

fn install_staged_flatpak(artifact: &Path, _app_id: &str, user: bool) -> Result<Vec<PathBuf>> {
    let flatpak_bin = find_in_path("flatpak", &std::env::var("PATH").unwrap_or_default()).context(
        "`flatpak` is not installed on PATH; install Flatpak to install .flatpak bundles",
    )?;
    let scope = if user { "--user" } else { "--system" };
    let output = std::process::Command::new(flatpak_bin)
        .args(["install", scope, "--noninteractive", "--or-update"])
        .arg(artifact)
        .output()
        .context("running `flatpak install`")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("flatpak install failed: {}", stderr.trim());
    }
    Ok(vec![artifact.to_path_buf()])
}

fn copy_dir_files_recursive(src: &Path, dst: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&dst_path)?;
            copy_dir_files_recursive(&src_path, &dst_path, out)?;
        } else {
            if let Some(parent) = dst_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src_path, &dst_path)?;
            out.push(dst_path);
        }
    }
    Ok(())
}

fn install_staged_nsite(
    staging_files: &Path,
    manifest_artifact: &Path,
    prefix: &Path,
    name: &str,
) -> Result<Vec<PathBuf>> {
    let safe_id = sanitize_appimage_id(name);
    let site_dir = prefix.join("share/npack/nsites").join(safe_id);
    fs::create_dir_all(&site_dir)?;
    let mut installed = Vec::new();
    copy_dir_files_recursive(staging_files, &site_dir, &mut installed)?;
    let manifest_dest = site_dir.join(".nsite-manifest.json");
    fs::copy(manifest_artifact, &manifest_dest)?;
    installed.push(manifest_dest);
    Ok(installed)
}

fn uninstall_flatpak(app_id: &str, user: bool) -> Result<()> {
    let flatpak_bin = find_in_path("flatpak", &std::env::var("PATH").unwrap_or_default())
        .context("`flatpak` is not installed on PATH; cannot uninstall Flatpak package")?;
    let scope = if user { "--user" } else { "--system" };
    let output = std::process::Command::new(flatpak_bin)
        .args(["uninstall", scope, "--noninteractive", app_id])
        .output()
        .context("running `flatpak uninstall`")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // If already uninstalled outside npack, allow npack metadata cleanup.
        if !stderr.contains("not installed") {
            bail!("flatpak uninstall failed: {}", stderr.trim());
        }
    }
    Ok(())
}

fn install_staged_npk(staging: &Path, prefix: &Path, entries: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut installed = Vec::new();
    let mut applied = Vec::new();
    let mut created_directories = Vec::new();
    let backup_root = staging.join(".npack-backups");
    for relative in entries {
        let result = (|| -> Result<()> {
            let source = staging.join(relative);
            let destination = prefix.join(relative);
            let metadata = fs::symlink_metadata(&source)?;
            if metadata.file_type().is_dir() {
                if !destination.exists() {
                    fs::create_dir_all(&destination)?;
                    created_directories.push(destination.clone());
                }
                return Ok(());
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            let backup = if destination.exists() || fs::symlink_metadata(&destination).is_ok() {
                let backup = backup_root.join(applied.len().to_string());
                backup_entry(&destination, &backup)?;
                Some(backup)
            } else {
                None
            };
            applied.push((destination.clone(), backup));
            if destination.exists() || fs::symlink_metadata(&destination).is_ok() {
                fs::remove_file(&destination)?;
            }
            if metadata.file_type().is_symlink() {
                symlink(fs::read_link(&source)?, &destination)?;
            } else if metadata.file_type().is_file() {
                fs::copy(&source, &destination)?;
                fs::set_permissions(&destination, metadata.permissions())?;
            } else {
                bail!("unsupported staged package entry: {}", relative.display());
            }
            installed.push(destination);
            Ok(())
        })();
        if let Err(error) = result {
            rollback_entries(&applied)?;
            rollback_directories(&created_directories)?;
            return Err(error);
        }
    }
    // The backups only exist to roll back this call's own writes and are
    // never read again. Leaving them under staging/ would keep npack
    // bookkeeping inside the payload root the host engine syncs from
    // (and double every staged package's disk usage).
    if backup_root.exists() {
        let _ = fs::remove_dir_all(&backup_root);
    }
    Ok(installed)
}

fn rollback_directories(directories: &[PathBuf]) -> Result<()> {
    for directory in directories.iter().rev() {
        match fs::remove_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn backup_entry(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        symlink(fs::read_link(source)?, destination)?;
    } else if metadata.file_type().is_file() {
        fs::copy(source, destination)?;
        fs::set_permissions(destination, metadata.permissions())?;
    } else {
        bail!(
            "cannot back up non-file installation path: {}",
            source.display()
        );
    }
    Ok(())
}

fn rollback_entries(entries: &[(PathBuf, Option<PathBuf>)]) -> Result<()> {
    for (destination, backup) in entries.iter().rev() {
        if destination.exists() || fs::symlink_metadata(destination).is_ok() {
            fs::remove_file(destination)?;
        }
        if let Some(backup) = backup
            && (backup.exists() || fs::symlink_metadata(backup).is_ok())
        {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::symlink_metadata(backup)?.file_type().is_symlink() {
                symlink(fs::read_link(backup)?, destination)?;
            } else {
                fs::copy(backup, destination)?;
                fs::set_permissions(destination, fs::metadata(backup)?.permissions())?;
            }
        }
    }
    Ok(())
}

/// One external tool that refreshes a freedesktop cache after a package store
/// mutation. Like `pkcheck` and `notify-send`, these tools are optional: a
/// missing tool or a failing run never fails the install or removal.
#[derive(Debug, PartialEq, Eq)]
struct DesktopCacheRefresh {
    program: &'static str,
    arguments: Vec<std::ffi::OsString>,
}

/// The cache refreshes `prefix` needs after package files were added or
/// removed.
///
/// `update-desktop-database` rewrites `mimeinfo.cache`, which is what makes a
/// new or removed `MimeType=`/`x-scheme-handler/` association visible to
/// `xdg-open` and the desktop shell. `gtk-update-icon-cache` rewrites a
/// theme's `icon-theme.cache`, but only themes that carry an `index.theme`
/// have one; a user-prefix hicolor directory often does not.
fn desktop_cache_refreshes(prefix: &Path) -> Vec<DesktopCacheRefresh> {
    let mut refreshes = Vec::new();
    let applications = prefix.join("share/applications");
    if applications.is_dir() {
        refreshes.push(DesktopCacheRefresh {
            program: "update-desktop-database",
            arguments: vec![applications.into_os_string()],
        });
    }
    let icons = prefix.join("share/icons/hicolor");
    if icons.join("index.theme").is_file() {
        refreshes.push(DesktopCacheRefresh {
            program: "gtk-update-icon-cache",
            arguments: vec!["--force".into(), "--quiet".into(), icons.into_os_string()],
        });
    }
    refreshes
}

fn refresh_desktop_caches(prefix: &Path) {
    for refresh in desktop_cache_refreshes(prefix) {
        let _ = std::process::Command::new(refresh.program)
            .args(&refresh.arguments)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn ensure_install_paths_available(
    paths: &[PathBuf],
    installed: &[InstalledPackage],
    publisher: &str,
    name: &str,
    _version: &str,
) -> Result<()> {
    for path in paths {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
            continue;
        }
        let owned_by_this_package = installed.iter().any(|package| {
            package.publisher == publisher
                && package.name == name
                && package.files.iter().any(|file| file == path)
        });
        if !owned_by_this_package {
            bail!(
                "refusing to overwrite unowned installed file: {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn extract_npk(archive_path: &Path, destination: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(destination)?;
    let file = fs::File::open(archive_path)?;
    let decoder = zstd::Decoder::new(file)?;
    let mut archive = tar::Archive::new(decoder);
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let relative = entry.path()?.into_owned();
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            bail!("unsafe path in .npk archive: {}", relative.display());
        }
        if !seen.insert(relative.clone()) {
            bail!("duplicate path in .npk archive: {}", relative.display());
        }
        if entry.header().entry_type().is_symlink() {
            let target = entry.link_name()?.context("symlink entry has no target")?;
            if symlink_target_escapes(&relative, &target) {
                bail!(
                    "unsafe symlink target in .npk archive: {}",
                    target.display()
                );
            }
        }
        let unpacked = entry.unpack_in(destination)?;
        if unpacked {
            files.push(destination.join(relative));
        }
    }
    Ok(files)
}

fn manifest_satisfies_dependency(manifest: &Manifest, dependency: &Dependency) -> bool {
    dependency
        .publisher
        .as_deref()
        .is_none_or(|publisher| publisher == manifest.publisher)
        && dependency.name == manifest.name
        && VersionReq::parse(&dependency.requirement)
            .ok()
            .and_then(|requirement| {
                Version::parse(&manifest.version)
                    .ok()
                    .map(|version| requirement.matches(&version))
            })
            .unwrap_or(false)
}

fn ensure_dependencies_available(manifest: &Manifest, store: &Path) -> Result<()> {
    let installed = installed_packages(Some(store))?;
    let system = system_capabilities();
    for conflict in &manifest.conflicts {
        let requirement = VersionReq::parse(&conflict.requirement).with_context(|| {
            format!(
                "invalid conflict version requirement for {}: {}",
                conflict.name, conflict.requirement
            )
        })?;
        if installed.iter().any(|package| {
            package.name == conflict.name
                && conflict
                    .publisher
                    .as_deref()
                    .is_none_or(|publisher| package.publisher == publisher)
                && Version::parse(&package.version)
                    .map(|version| requirement.matches(&version))
                    .unwrap_or(false)
        }) {
            bail!(
                "package {} conflicts with installed {} {}",
                manifest.name,
                conflict.name,
                conflict.requirement
            );
        }
    }
    for dependency in &manifest.dependencies {
        let requirement = VersionReq::parse(&dependency.requirement).with_context(|| {
            format!(
                "invalid version requirement for {}: {}",
                dependency.name, dependency.requirement
            )
        })?;
        let satisfied = installed.iter().any(|package| {
            package.name == dependency.name
                && dependency
                    .publisher
                    .as_deref()
                    .is_none_or(|publisher| package.publisher == publisher)
                && Version::parse(&package.version)
                    .map(|version| requirement.matches(&version))
                    .unwrap_or(false)
        });
        if !satisfied {
            bail!(
                "missing dependency {} {} (install it before {})",
                dependency.name,
                dependency.requirement,
                manifest.name
            );
        }
    }
    for requirement in &manifest.runtime_requires {
        if !installed.iter().any(|package| {
            package
                .provides
                .iter()
                .any(|provided| capability_satisfies(requirement, provided))
        }) && !system
            .iter()
            .any(|provided| capability_satisfies(requirement, provided))
        {
            bail!(
                "missing runtime capability {requirement} (provide it before {})",
                manifest.name
            );
        }
    }
    Ok(())
}

fn capability_satisfies(requirement: &str, provided: &str) -> bool {
    let Some((name, constraint)) = requirement.split_once(' ') else {
        return requirement == provided;
    };
    let Some((provided_name, provided_version)) = provided.rsplit_once('@') else {
        return false;
    };
    if name != provided_name {
        return false;
    }
    let Ok(requirement) = VersionReq::parse(constraint) else {
        return false;
    };
    let Ok(version) = Version::parse(provided_version) else {
        return false;
    };
    requirement.matches(&version)
}

fn system_capabilities() -> HashSet<String> {
    let mut capabilities = HashSet::from([format!("system:{OS}"), format!("system:{ARCH}")]);
    for directory in host_library_directories() {
        if let Ok(entries) = fs::read_dir(directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if (name.starts_with("lib") || name.starts_with("ld-")) && name.contains(".so") {
                    capabilities.insert(name);
                }
            }
        }
    }
    capabilities
}

fn host_library_directories() -> Vec<PathBuf> {
    let mut directories = vec![
        PathBuf::from("/lib"),
        PathBuf::from("/lib64"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/usr/lib64"),
    ];
    let multiarch = match ARCH {
        "x86_64" => Some("x86_64-linux-gnu"),
        "aarch64" => Some("aarch64-linux-gnu"),
        "x86" => Some("i386-linux-gnu"),
        "arm" => Some("arm-linux-gnueabihf"),
        _ => None,
    };
    if let Some(multiarch) = multiarch {
        directories.extend([
            PathBuf::from("/lib").join(multiarch),
            PathBuf::from("/usr/lib").join(multiarch),
        ]);
    }
    directories
}

fn installed_packages(store: Option<&Path>) -> Result<Vec<InstalledPackage>> {
    let root = store
        .map(Path::to_path_buf)
        .unwrap_or_else(default_system_store);
    let path = root.join("installed.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn verify_installed(store: Option<&Path>, user: bool) -> Result<()> {
    let root = install_paths(store, user).0;
    let packages = installed_packages(Some(&root))?;
    for package in &packages {
        let actual = hash_file(&package.artifact).with_context(|| {
            format!(
                "reading artifact for {}/{} {}",
                display_publisher(&package.publisher),
                package.name,
                package.version
            )
        })?;
        if actual != package.sha256.to_ascii_lowercase() {
            bail!(
                "installed artifact hash mismatch for {}/{} {}",
                display_publisher(&package.publisher),
                package.name,
                package.version
            );
        }
        for file in &package.files {
            if fs::symlink_metadata(file).is_err() {
                bail!(
                    "installed file is missing for {}/{} {}: {}",
                    display_publisher(&package.publisher),
                    package.name,
                    package.version,
                    file.display()
                );
            }
        }
        println!(
            "verified {}/{} {}",
            display_publisher(&package.publisher),
            package.name,
            package.version
        );
    }
    Ok(())
}

#[cfg(test)]
fn remove_package(package: &str, store: Option<&Path>) -> Result<()> {
    remove_package_at(package, store, false)
}

fn remove_package_at(package: &str, store: Option<&Path>, user: bool) -> Result<()> {
    let (publisher, name) = package
        .split_once('/')
        .context("package reference must be publisher/name")?;
    let publisher = normalize_publisher_reference(publisher);
    if publisher.is_empty() || name.is_empty() || publisher.contains('/') || name.contains('/') {
        bail!("package reference must be publisher/name");
    }
    let (root, prefix) = install_paths(store, user);
    let transaction =
        StoreTransaction::begin(&root, "remove", &format!("{publisher}/{name}"), &root)?;
    let before: Vec<HistoryVersion> = installed_packages(Some(&root))?
        .into_iter()
        .filter(|installed| installed.publisher == publisher && installed.name == name)
        .map(|installed| HistoryVersion {
            version: installed.version,
            sha256: installed.sha256,
        })
        .collect();
    let removed = remove_locked_with_scope(&publisher, name, package, &root, user)?;
    transaction.commit()?;
    refresh_desktop_caches(&prefix);
    for version in before {
        append_history(
            &root,
            &HistoryEntry {
                at: now_unix(),
                action: "remove".into(),
                publisher: publisher.clone(),
                name: name.to_owned(),
                from: Some(version),
                to: None,
            },
        );
    }
    println!("removed {package} ({removed} version(s))");
    Ok(())
}

#[allow(dead_code)]
fn remove_locked(publisher: &str, name: &str, package: &str, root: &Path) -> Result<usize> {
    remove_locked_with_scope(publisher, name, package, root, false)
}

fn remove_locked_with_scope(
    publisher: &str,
    name: &str,
    package: &str,
    root: &Path,
    user: bool,
) -> Result<usize> {
    let packages = installed_packages(Some(root))?;
    if packages.iter().any(|installed| {
        installed.dependencies.iter().any(|dependency| {
            dependency.name == name
                && dependency
                    .publisher
                    .as_deref()
                    .is_none_or(|dependency_publisher| dependency_publisher == publisher)
        })
    }) {
        bail!("cannot remove {package}: it is required by an installed package");
    }
    let removed = packages
        .iter()
        .filter(|installed| installed.publisher == publisher && installed.name == name)
        .collect::<Vec<_>>();
    let remaining_candidates = packages
        .iter()
        .filter(|installed| !(installed.publisher == publisher && installed.name == name))
        .collect::<Vec<_>>();
    let system = system_capabilities();
    for dependent in &remaining_candidates {
        for requirement in &dependent.runtime_requires {
            let target_provides = removed.iter().any(|installed| {
                installed
                    .provides
                    .iter()
                    .any(|provided| capability_satisfies(requirement, provided))
            });
            let alternative_exists = remaining_candidates.iter().any(|installed| {
                installed
                    .provides
                    .iter()
                    .any(|provided| capability_satisfies(requirement, provided))
            }) || system
                .iter()
                .any(|provided| capability_satisfies(requirement, provided));
            if target_provides && !alternative_exists {
                bail!(
                    "cannot remove {package}: it provides runtime capability {requirement} required by {}/{}",
                    dependent.publisher,
                    dependent.name
                );
            }
        }
    }
    let mut remaining = Vec::new();
    let mut removed = 0;
    for installed in &packages {
        if installed.publisher == publisher && installed.name == name {
            if installed.format == "flatpak" {
                let app_id = installed.app_id.as_deref().unwrap_or(&installed.name);
                uninstall_flatpak(app_id, user)?;
            }
            for file in &installed.files {
                let owned_by_other_package = packages.iter().any(|other| {
                    !(other.publisher == installed.publisher
                        && other.name == installed.name
                        && other.version == installed.version)
                        && other.files.iter().any(|other_file| other_file == file)
                });
                if owned_by_other_package {
                    continue;
                }
                if (file.is_file()
                    || fs::symlink_metadata(file)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink()))
                    && (file.exists() || fs::symlink_metadata(file).is_ok())
                {
                    fs::remove_file(file)?;
                }
            }
            let package_dir = root
                .join("packages")
                .join(&installed.publisher)
                .join(&installed.name)
                .join(&installed.version);
            if package_dir.exists() {
                fs::remove_dir_all(&package_dir)?;
            }
            removed += 1;
        } else {
            remaining.push(installed.clone());
        }
    }
    if removed == 0 {
        bail!("package {package} is not installed");
    }
    fs::write(
        root.join("installed.json"),
        serde_json::to_vec_pretty(&remaining)?,
    )?;
    Ok(removed)
}

// ---------------------------------------------------------------------------
// npack doctor
//
// Diagnoses a setup without changing it. Each check is a small function that
// takes what it needs and returns `Finding`s, so it can be tested on its own;
// `doctor_command` only gathers inputs, runs them and prints the result.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Ok,
    /// Worth knowing, nothing to fix.
    Info,
    /// Something is off but npack still works.
    Warn,
    /// npack cannot do its job until this is fixed.
    Fail,
}

#[derive(Debug, Clone, Serialize)]
struct Finding {
    level: Level,
    area: &'static str,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// What to do about it, in words a person can act on.
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl Finding {
    fn new(level: Level, area: &'static str, title: impl Into<String>) -> Self {
        Self {
            level,
            area,
            title: title.into(),
            detail: None,
            fix: None,
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

fn doctor_has_failures(findings: &[Finding]) -> bool {
    findings.iter().any(|finding| finding.level == Level::Fail)
}

/// Config file and trust list. Returns the config the other checks should use.
fn doctor_config(path: Option<&Path>) -> (Vec<Finding>, Config) {
    let mut findings = Vec::new();
    let config = match load_config_from(path) {
        Ok(config) => config,
        Err(error) => {
            findings.push(
                Finding::new(Level::Fail, "Config", "The config file can't be read")
                    .detail(format!("{error:#}"))
                    .fix("Fix the TOML syntax in the file above, or move it aside to start fresh."),
            );
            let mut fallback = Config::default();
            fallback.apply_defaults();
            return (findings, fallback);
        }
    };
    let shown = path.map_or_else(
        || "(no config directory)".to_owned(),
        |p| p.display().to_string(),
    );
    if config.first_run {
        findings.push(
            Finding::new(
                Level::Info,
                "Config",
                "No config file yet, so built-in settings are in use",
            )
            .detail(format!(
                "It will be created at {shown} when you change a setting."
            )),
        );
    } else {
        findings.push(Finding::new(Level::Ok, "Config", "Config file is valid").detail(shown));
    }
    if config.relays_defaulted && !config.first_run {
        findings.push(
            Finding::new(Level::Info, "Config", "Using the built-in relays")
                .detail("[network].relays is empty. Add your own to change them."),
        );
    }
    if config.blossom_defaulted && !config.first_run {
        findings.push(
            Finding::new(Level::Info, "Config", "Using the built-in download servers")
                .detail("[storage].blossom is empty. Add your own to change them."),
        );
    }
    let bad: Vec<&String> = config
        .trust
        .publishers
        .iter()
        .filter(|entry| PublicKey::parse(entry).is_err())
        .collect();
    if !bad.is_empty() {
        findings.push(
            Finding::new(
                Level::Fail,
                "Trust",
                format!("{} trusted publisher entr{} can't be understood", bad.len(), if bad.len() == 1 { "y" } else { "ies" }),
            )
            .detail(bad.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", "))
            .fix("Each entry must be an npub or a 64-character hex key. Remove it with `npack trust remove`, or fix the file."),
        );
    } else if config.trust.publishers.is_empty() {
        findings.push(
            Finding::new(Level::Info, "Trust", "No publishers are trusted yet")
                .detail("The command line accepts any publisher until you trust one; the GUI asks before installing from anyone new.")
                .fix("Trust a publisher with `npack trust add <name@domain|npub>`."),
        );
    } else {
        findings.push(Finding::new(
            Level::Ok,
            "Trust",
            format!("{} trusted publisher(s)", config.trust.publishers.len()),
        ));
    }
    (findings, config)
}

/// The package store: permissions, locks, `installed.json` and the files and
/// archives it describes. Read-only apart from a tiny temporary file used to
/// test that the directory is writable.
fn doctor_store(root: &Path) -> Vec<Finding> {
    let mut findings = Vec::new();
    if !root.exists() {
        findings.push(
            Finding::new(Level::Info, "Store", "Nothing has been installed yet").detail(format!(
                "The store at {} is created by the first install.",
                root.display()
            )),
        );
        return findings;
    }
    let probe = root.join(format!(".npack-doctor-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            findings.push(
                Finding::new(Level::Ok, "Store", "The package store is writable")
                    .detail(root.display().to_string()),
            );
        }
        Err(error) => findings.push(
            Finding::new(Level::Fail, "Store", "The package store isn't writable")
                .detail(format!("{}: {error}", root.display()))
                .fix("Check the folder's permissions, or use `--user` to work in your own folder."),
        ),
    }
    match fs::read_to_string(store_lock_path(root)) {
        Ok(contents) => {
            let pid: u32 = contents.trim().parse().unwrap_or(0);
            if pid != 0 && process_is_alive(pid) {
                findings.push(Finding::new(
                    Level::Info,
                    "Store",
                    format!("An npack operation is running (pid {pid})"),
                ));
            } else {
                findings.push(
                    Finding::new(Level::Warn, "Store", "An earlier npack operation was interrupted")
                        .detail(format!("Its lock (pid {pid}) is stale."))
                        .fix("Nothing to do: the next install or remove undoes the half-finished change by itself."),
                );
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if transaction_journal_path(root).exists() {
                findings.push(
                    Finding::new(Level::Warn, "Store", "A transaction record was left behind")
                        .fix("The next install or remove cleans it up."),
                );
            }
        }
        Err(_) => {}
    }
    let installed_path = root.join("installed.json");
    match fs::read(&installed_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            findings.push(Finding::new(Level::Info, "Packages", "No packages are installed"));
        }
        Err(error) => findings.push(
            Finding::new(Level::Fail, "Packages", "The list of installed packages can't be read")
                .detail(format!("{}: {error}", installed_path.display())),
        ),
        Ok(bytes) => match serde_json::from_slice::<Vec<InstalledPackage>>(&bytes) {
            Err(error) => findings.push(
                Finding::new(Level::Fail, "Packages", "The list of installed packages is damaged")
                    .detail(format!("{}: {error}", installed_path.display()))
                    .fix("Restore it from a backup. Package files are untouched, so reinstalling the packages repairs this."),
            ),
            Ok(packages) => findings.extend(doctor_installed(&packages)),
        },
    }
    findings
}

/// Checks every installed package's archive hash and file list, reporting all
/// problems (unlike `verify-installed`, which stops at the first).
fn doctor_installed(packages: &[InstalledPackage]) -> Vec<Finding> {
    let mut problems = Vec::new();
    for package in packages {
        let name = format!(
            "{}/{} {}",
            display_publisher(&package.publisher),
            package.name,
            package.version
        );
        match hash_file(&package.artifact) {
            Ok(hash) if hash.eq_ignore_ascii_case(&package.sha256) => {}
            Ok(_) => problems.push(format!(
                "{name}: the stored archive no longer matches its recorded hash"
            )),
            Err(_) => problems.push(format!("{name}: the stored archive is missing")),
        }
        let missing = package
            .files
            .iter()
            .filter(|file| fs::symlink_metadata(file).is_err())
            .count();
        if missing > 0 {
            problems.push(format!("{name}: {missing} installed file(s) are missing"));
        }
    }
    if packages.is_empty() {
        return vec![Finding::new(
            Level::Info,
            "Packages",
            "No packages are installed",
        )];
    }
    if problems.is_empty() {
        return vec![Finding::new(
            Level::Ok,
            "Packages",
            format!("{} installed package(s) are intact", packages.len()),
        )];
    }
    let shown = problems.iter().take(5).cloned().collect::<Vec<_>>();
    let more = problems.len().saturating_sub(5);
    let mut detail = shown.join("\n");
    if more > 0 {
        detail.push_str(&format!("\nand {more} more"));
    }
    vec![
        Finding::new(
            Level::Warn,
            "Packages",
            format!("{} installed package problem(s) found", problems.len()),
        )
        .detail(detail)
        .fix("Reinstall the affected packages with `npack update <package>`, or remove them."),
    ]
}

/// The local catalogue: present, readable, and not stale.
fn doctor_catalogue(root: &Path, now: u64) -> Vec<Finding> {
    match load_catalogue(root) {
        Ok(None) => vec![
            Finding::new(
                Level::Info,
                "Catalogue",
                "The software catalogue hasn't been downloaded yet",
            )
            .fix("Run `npack refresh`. The GUI does this automatically the first time you browse."),
        ],
        Err(error) => vec![
            Finding::new(
                Level::Warn,
                "Catalogue",
                "The local catalogue can't be read",
            )
            .detail(format!("{error:#}"))
            .fix("Run `npack refresh` to rebuild it."),
        ],
        Ok(Some(catalogue)) => {
            let days = now.saturating_sub(catalogue.created_at) / 86_400;
            let title = format!(
                "The catalogue lists {} release(s) and is {days} day(s) old",
                catalogue.releases.len()
            );
            if days >= 7 {
                vec![
                    Finding::new(Level::Warn, "Catalogue", title)
                        .fix("Run `npack refresh` to pick up new software."),
                ]
            } else {
                vec![Finding::new(Level::Ok, "Catalogue", title)]
            }
        }
    }
}

/// Finds an executable on `path` (a `PATH`-style string) without running it.
fn find_in_path(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| {
            fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Optional helpers some features rely on, and whether the daily update check
/// is set up.
fn doctor_tools(path: &str, home: Option<&Path>) -> Vec<Finding> {
    let mut findings = Vec::new();
    if find_in_path("notify-send", path).is_some() {
        findings.push(Finding::new(
            Level::Ok,
            "Tools",
            "Desktop notifications are available (notify-send)",
        ));
    } else {
        findings.push(
            Finding::new(
                Level::Info,
                "Tools",
                "notify-send isn't installed, so update notifications can't be shown",
            )
            .fix("Install libnotify (libnotify-bin on Debian and Ubuntu) if you want them."),
        );
    }
    if find_in_path("pkcheck", path).is_some() {
        findings.push(Finding::new(
            Level::Ok,
            "Tools",
            "PolicyKit is available (pkcheck)",
        ));
    } else {
        findings.push(
            Finding::new(Level::Info, "Tools", "PolicyKit (pkcheck) isn't installed")
                .detail("Only the system-wide service needs it, to ask for an administrator's password.")
                .fix("Install polkit if you plan to run `npack daemon --system`."),
        );
    }
    let timer = home.map(|home| home.join(".config/systemd/user/npack-update-check.timer"));
    if timer.as_deref().is_some_and(Path::exists) {
        findings.push(Finding::new(
            Level::Ok,
            "Tools",
            "The daily update check is installed",
        ));
    } else {
        findings.push(
            Finding::new(Level::Info, "Tools", "The daily update check isn't set up")
                .fix("Copy packaging/npack-update-check.{service,timer} to ~/.config/systemd/user/ and run `systemctl --user enable --now npack-update-check.timer`."),
        );
    }
    if find_in_path("flatpak", path).is_some() {
        findings.push(Finding::new(
            Level::Ok,
            "Tools",
            "Flatpak is available (flatpak)",
        ));
    } else {
        findings.push(
            Finding::new(
                Level::Info,
                "Tools",
                "Flatpak isn't installed, so NIP-82 .flatpak bundles can't be installed",
            )
            .fix("Install flatpak if you want to install sandboxed Flatpak bundles."),
        );
    }
    if is_nixos_at(Path::new("/etc/NIXOS"), path) {
        if find_appimage_runner(path).is_some() {
            findings.push(Finding::new(
                Level::Ok,
                "Tools",
                "NixOS detected with appimage-run available for AppImages",
            ));
        } else {
            findings.push(
                Finding::new(
                    Level::Info,
                    "Tools",
                    "NixOS detected without appimage-run; AppImage wrappers will invoke binaries directly",
                )
                .fix("Enable `programs.appimage.enable = true;` in your NixOS configuration to run AppImages."),
            );
        }
    }
    findings
}

/// Whether a local npackd answers on `socket`. It is optional, so "not
/// running" is information, not a problem.
fn doctor_daemon(label: &str, socket: &Path) -> Finding {
    use std::io::{BufRead, BufReader};
    let area = "Service";
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket) else {
        return Finding::new(
            Level::Info,
            area,
            format!("The {label} service isn't running"),
        )
        .detail("It's optional: the command line works without it, and the GUI needs it.")
        .fix(if label == "user" {
            "Start it with `npack daemon`."
        } else {
            "Start it with `systemctl start npackd-system` or `sudo npack daemon --system`."
        });
    };
    let timeout = Some(std::time::Duration::from_secs(3));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    if stream
        .write_all(b"{\"id\":1,\"method\":\"GetConfig\",\"params\":{}}\n")
        .is_err()
    {
        return Finding::new(
            Level::Warn,
            area,
            format!("The {label} service didn't accept a request"),
        );
    }
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).is_err() || line.is_empty() {
        return Finding::new(
            Level::Warn,
            area,
            format!("The {label} service didn't answer"),
        )
        .fix("Restart it.");
    }
    match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(reply) if reply.get("error_code").and_then(|c| c.as_str()) == Some("unknown_method") => {
            Finding::new(
                Level::Warn,
                area,
                format!("The {label} service is older than this npack"),
            )
            .fix("Restart it so it runs the installed version.")
        }
        Ok(_) => Finding::new(Level::Ok, area, format!("The {label} service is running"))
            .detail(socket.display().to_string()),
        Err(_) => Finding::new(
            Level::Warn,
            area,
            format!("The {label} service sent a reply that wasn't understood"),
        ),
    }
}

const DOCTOR_NETWORK_SECS: u64 = 8;

/// Whether a relay accepts a WebSocket connection, and how long that took.
async fn doctor_relay(url: &str, wait: std::time::Duration) -> Finding {
    let started = std::time::Instant::now();
    let client = Client::default();
    let outcome = async {
        client.add_relay(url).await.map_err(|e| e.to_string())?;
        client.connect().await;
        let relay = client
            .relay(url)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "the relay address wasn't accepted".to_owned())?;
        while started.elapsed() < wait {
            if relay.status() == RelayStatus::Connected {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Err(format!(
            "no connection within {} seconds",
            wait.as_secs().max(1)
        ))
    }
    .await;
    client.disconnect().await;
    match outcome {
        Ok(()) => Finding::new(
            Level::Ok,
            "Relays",
            format!("{url} answered in {} ms", started.elapsed().as_millis()),
        ),
        Err(error) => {
            Finding::new(Level::Warn, "Relays", format!("{url} didn't answer")).detail(error)
        }
    }
}

/// Whether a download server answers at all. Blossom servers often return 404
/// for `/`, which still proves the server is up.
async fn doctor_blossom(url: &str, wait: std::time::Duration) -> Finding {
    let started = std::time::Instant::now();
    let client = match reqwest::Client::builder().timeout(wait).build() {
        Ok(client) => client,
        Err(error) => {
            return Finding::new(
                Level::Warn,
                "Downloads",
                format!("{url} couldn't be checked"),
            )
            .detail(error.to_string());
        }
    };
    match client.get(url).send().await {
        Ok(response) => Finding::new(
            Level::Ok,
            "Downloads",
            format!(
                "{url} answered in {} ms (HTTP {})",
                started.elapsed().as_millis(),
                response.status().as_u16()
            ),
        ),
        Err(error) => Finding::new(Level::Warn, "Downloads", format!("{url} didn't answer"))
            .detail(error.to_string()),
    }
}

/// Checks every relay and download server at once, then says what the results
/// mean together: one dead relay is a warning, no working relay is a failure.
async fn doctor_network(
    relays: &[String],
    servers: &[String],
    wait: std::time::Duration,
) -> Vec<Finding> {
    let (relay_findings, server_findings) = tokio::join!(
        futures_util::future::join_all(relays.iter().map(|relay| doctor_relay(relay, wait))),
        futures_util::future::join_all(servers.iter().map(|server| doctor_blossom(server, wait))),
    );
    let mut findings = relay_findings.clone();
    if !relays.is_empty() && relay_findings.iter().all(|f| f.level != Level::Ok) {
        findings.push(
            Finding::new(
                Level::Fail,
                "Relays",
                "No relay is reachable, so browsing and installing won't work",
            )
            .fix("Check your internet connection, then your relay list in Settings or [network].relays."),
        );
    }
    findings.extend(server_findings.clone());
    if !servers.is_empty() && server_findings.iter().all(|f| f.level != Level::Ok) {
        findings.push(
            Finding::new(Level::Warn, "Downloads", "No download server is reachable")
                .detail("Packages can still be fetched from the addresses their publishers list.")
                .fix("Check your internet connection, then [storage].blossom."),
        );
    }
    findings
}

/// The report as text, grouped by area in the order each first appears.
fn render_doctor_report(findings: &[Finding]) -> String {
    let mut areas: Vec<&'static str> = Vec::new();
    for finding in findings {
        if !areas.contains(&finding.area) {
            areas.push(finding.area);
        }
    }
    let mut out = String::new();
    for area in areas {
        out.push_str(&format!("\n{area}\n"));
        for finding in findings.iter().filter(|f| f.area == area) {
            let mark = match finding.level {
                Level::Ok => green("✓"),
                Level::Info => "·".to_owned(),
                Level::Warn => yellow("!"),
                Level::Fail => red("✗"),
            };
            out.push_str(&format!("  {mark} {}\n", finding.title));
            for line in finding.detail.iter().flat_map(|d| d.lines()) {
                out.push_str(&format!("      {line}\n"));
            }
            if let Some(fix) = &finding.fix {
                out.push_str(&format!("      → {fix}\n"));
            }
        }
    }
    let count = |level| findings.iter().filter(|f| f.level == level).count();
    let (failures, warnings) = (count(Level::Fail), count(Level::Warn));
    out.push('\n');
    out.push_str(&match (failures, warnings) {
        (0, 0) => green("Everything looks good."),
        (0, w) => format!("{} {w} warning(s) to look at.", green("npack is working.")),
        (f, 0) => format!(
            "{} {f} problem(s) stop npack working.",
            red("Needs attention:")
        ),
        (f, w) => format!(
            "{} {f} problem(s) stop npack working, plus {w} warning(s).",
            red("Needs attention:")
        ),
    });
    out.push('\n');
    out
}

/// Everything a doctor run needs to know, so the CLI and the daemon share the
/// same checks and tests can point them at temporary directories.
#[derive(Debug, Clone)]
struct DoctorPlan {
    config_path: Option<PathBuf>,
    package_root: PathBuf,
    catalogue_root: PathBuf,
    offline: bool,
    /// Probe the local service sockets. The daemon turns this off: a service
    /// asking itself whether it is running proves nothing (and would have to
    /// wait on its own socket).
    probe_service: bool,
    path_env: String,
    home: Option<PathBuf>,
    wait: std::time::Duration,
}

impl DoctorPlan {
    fn new(store: Option<&Path>, user: bool, offline: bool, probe_service: bool) -> Self {
        Self {
            config_path: config_file_path(),
            package_root: install_paths(store, user).0,
            catalogue_root: store.map_or_else(default_store, Path::to_path_buf),
            offline,
            probe_service,
            path_env: std::env::var("PATH").unwrap_or_default(),
            home: dirs::home_dir(),
            wait: std::time::Duration::from_secs(DOCTOR_NETWORK_SECS),
        }
    }
}

/// The checks that only touch the local machine. Synchronous (it hashes
/// installed archives), so callers on an async runtime run it on a blocking
/// thread.
fn doctor_local(plan: &DoctorPlan) -> (Vec<Finding>, Config) {
    let (mut findings, config) = doctor_config(plan.config_path.as_deref());
    findings.extend(doctor_store(&plan.package_root));
    findings.extend(doctor_catalogue(&plan.catalogue_root, now_unix()));
    if plan.probe_service {
        findings.push(doctor_daemon(
            "user",
            &daemon_socket_path(None, DaemonRole::User),
        ));
        let system_socket = daemon_socket_path(None, DaemonRole::System);
        if system_socket.exists() {
            findings.push(doctor_daemon("system", &system_socket));
        }
    } else {
        findings.push(Finding::new(
            Level::Ok,
            "Service",
            "This service is running",
        ));
    }
    findings.extend(doctor_tools(&plan.path_env, plan.home.as_deref()));
    (findings, config)
}

/// Runs every check and returns the findings in report order.
async fn doctor_findings(plan: DoctorPlan) -> Vec<Finding> {
    let local_plan = plan.clone();
    let (mut findings, config) = tokio::task::spawn_blocking(move || doctor_local(&local_plan))
        .await
        .unwrap_or_else(|error| {
            (
                vec![
                    Finding::new(Level::Warn, "Config", "A local check stopped unexpectedly")
                        .detail(error.to_string()),
                ],
                Config::default(),
            )
        });
    if plan.offline {
        findings.push(Finding::new(
            Level::Info,
            "Network",
            "Skipped the relay and download checks (--offline)",
        ));
    } else {
        findings.extend(
            doctor_network(&config.network.relays, &config.storage.blossom, plan.wait).await,
        );
    }
    findings
}

/// `npack doctor`. Returns false if anything that stops npack working was found.
async fn doctor_command(
    store: Option<&Path>,
    user: bool,
    offline: bool,
    json: bool,
) -> Result<bool> {
    let findings = doctor_findings(DoctorPlan::new(store, user, offline, true)).await;
    if json {
        println!("{}", serde_json::to_string_pretty(&findings)?);
    } else {
        print!("npack doctor\n{}", render_doctor_report(&findings));
    }
    Ok(!doctor_has_failures(&findings))
}

#[derive(Debug, Deserialize, Default)]
struct RunDoctorParams {
    /// Skip the relay and download-server checks.
    #[serde(default)]
    offline: bool,
    #[serde(default)]
    user: bool,
    #[serde(default)]
    store: Option<PathBuf>,
}

/// How long a finished health check is reused. Only enough to absorb a burst of
/// identical requests; a person pressing "Check again" a few seconds after
/// fixing something gets fresh results.
const DOCTOR_CACHE_SECS: u64 = 3;

/// `RunDoctor`: the same checks as `npack doctor`, as structured findings.
/// Read-only and open to any local user, so runs are serialised (one at a time)
/// and a burst of identical requests shares one result.
async fn daemon_run_doctor(
    state: &Arc<DaemonState>,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    let params: RunDoctorParams =
        serde_json::from_value(params).context("invalid RunDoctor params")?;
    let config = state.config();
    let user = params.user || config.install.user;
    let key = (params.offline, user, params.store.clone());
    let _one_at_a_time = state.doctor_gate.lock().await;
    let reusable = state.doctor_cache.lock().ok().and_then(|cache| {
        cache
            .as_ref()
            .filter(|(at, cached_key, _)| {
                at.elapsed() < std::time::Duration::from_secs(DOCTOR_CACHE_SECS)
                    && *cached_key == key
            })
            .map(|(_, _, findings)| findings.clone())
    });
    let findings = match reusable {
        Some(findings) => findings,
        None => {
            let mut plan = DoctorPlan::new(params.store.as_deref(), user, params.offline, false);
            plan.config_path = state.config_path.clone();
            let findings = doctor_findings(plan).await;
            if let Ok(mut cache) = state.doctor_cache.lock() {
                *cache = Some((std::time::Instant::now(), key, findings.clone()));
            }
            findings
        }
    };
    Ok(serde_json::json!({
        "healthy": !doctor_has_failures(&findings),
        "findings": findings,
    }))
}

// ---------------------------------------------------------------------------
// History and rollback
//
// Every install, upgrade, downgrade, rollback and removal appends one line to
// `<store>/history.jsonl`. Upgrades leave the old version's archive in its own
// directory and the signed release event for every resolved version is cached,
// so rolling back is an ordinary install of the stored archive, re-checked
// against both its recorded hash and the cached signed metadata, with no
// network and no separate "restore files" mechanism to go wrong.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct HistoryVersion {
    version: String,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct HistoryEntry {
    /// Unix seconds.
    at: u64,
    /// `install`, `upgrade`, `downgrade`, `reinstall`, `rollback` or `remove`.
    action: String,
    publisher: String,
    name: String,
    #[serde(default)]
    from: Option<HistoryVersion>,
    #[serde(default)]
    to: Option<HistoryVersion>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn history_path(root: &Path) -> PathBuf {
    root.join("history.jsonl")
}

/// Appends one entry. History is a convenience record: failing to write it
/// warns but never fails (or undoes) the install or removal that succeeded.
fn append_history(root: &Path, entry: &HistoryEntry) {
    let write = || -> Result<()> {
        fs::create_dir_all(root)?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(history_path(root))?;
        let mut line = serde_json::to_string(entry)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        Ok(())
    };
    if let Err(error) = write() {
        eprintln!("warning: could not record history: {error:#}");
    }
}

/// All entries, oldest first. Lines that do not parse are skipped.
fn load_history(root: &Path) -> Vec<HistoryEntry> {
    fs::read_to_string(history_path(root))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn history_action(previous: Option<&HistoryVersion>, new: &HistoryVersion) -> &'static str {
    let Some(previous) = previous else {
        return "install";
    };
    match (
        Version::parse(&previous.version),
        Version::parse(&new.version),
    ) {
        (Ok(old), Ok(new_version)) if new_version > old => "upgrade",
        (Ok(old), Ok(new_version)) if new_version < old => "downgrade",
        _ => "reinstall",
    }
}

/// The version `installed` replaced, according to history: the `from` of the
/// newest entry that produced exactly this version and archive. After a
/// rollback this is the version rolled back from, so running it again
/// switches forward.
fn rollback_target(
    history: &[HistoryEntry],
    installed: &InstalledPackage,
) -> Option<HistoryVersion> {
    history
        .iter()
        .rev()
        .find(|entry| {
            entry.publisher == installed.publisher
                && entry.name == installed.name
                && entry.to.as_ref().is_some_and(|to| {
                    to.version == installed.version
                        && to.sha256.eq_ignore_ascii_case(&installed.sha256)
                })
        })
        .and_then(|entry| entry.from.clone())
}

/// `YYYY-MM-DD HH:MM` in UTC.
fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let remainder = secs % 86_400;
    let (hour, minute) = (remainder / 3600, (remainder % 3600) / 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn split_package_reference(package: &str) -> Result<(String, String)> {
    let (publisher, name) = package
        .split_once('/')
        .context("package reference must be publisher/name")?;
    let publisher = normalize_publisher_reference(publisher);
    if publisher.is_empty() || name.is_empty() || publisher.contains('/') || name.contains('/') {
        bail!("package reference must be publisher/name");
    }
    Ok((publisher, name.to_owned()))
}

fn history_command(
    package: Option<&str>,
    limit: usize,
    store: Option<&Path>,
    user: bool,
) -> Result<()> {
    let root = install_paths(store, user).0;
    let filter = package.map(split_package_reference).transpose()?;
    let entries: Vec<HistoryEntry> = load_history(&root)
        .into_iter()
        .rev()
        .filter(|entry| {
            filter.as_ref().is_none_or(|(publisher, name)| {
                &entry.publisher == publisher && &entry.name == name
            })
        })
        .take(limit)
        .collect();
    if entries.is_empty() {
        println!("No history recorded.");
        return Ok(());
    }
    for entry in entries {
        let change = match (&entry.from, &entry.to) {
            (Some(from), Some(to)) => format!("{} -> {}", from.version, to.version),
            (None, Some(to)) => to.version.clone(),
            (Some(from), None) => from.version.clone(),
            (None, None) => String::new(),
        };
        println!(
            "{}  {:<9} {}/{} {change}",
            format_utc(entry.at),
            entry.action,
            display_publisher(&entry.publisher),
            entry.name
        );
    }
    Ok(())
}

/// Everything needed to switch an installed package back, already verified.
struct RollbackPlan {
    current: HistoryVersion,
    target: HistoryVersion,
    artifact: PathBuf,
    release: Event,
}

/// Works out, without changing anything, whether `installed` can be switched
/// back and to what: history names the target; its stored archive must still
/// hash to the recorded value; and the signed release event cached when it was
/// first installed must be present and valid.
fn plan_rollback(root: &Path, installed: &InstalledPackage) -> Result<RollbackPlan> {
    let reference = format!(
        "{}/{}",
        display_publisher(&installed.publisher),
        installed.name
    );
    let target = rollback_target(&load_history(root), installed).with_context(|| {
        format!("no earlier version of {reference} is recorded to roll back to")
    })?;
    let directory = root
        .join("packages")
        .join(&installed.publisher)
        .join(&installed.name)
        .join(&target.version);
    // The archive is stored under whatever name the download had, so find it
    // by what it is: a file in the version's directory with the recorded hash.
    let files: Vec<PathBuf> = fs::read_dir(&directory)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    if files.is_empty() {
        bail!(
            "the stored archive for {reference} {} is gone ({} has no archive)",
            target.version,
            directory.display()
        );
    }
    let artifact = files
        .into_iter()
        .find(|path| hash_file(path).is_ok_and(|hash| hash.eq_ignore_ascii_case(&target.sha256)))
        .with_context(|| {
            format!(
                "the stored archive for {reference} {} no longer matches its recorded SHA-256; refusing to roll back",
                target.version
            )
        })?;
    let release = load_cached_release(
        root,
        &LockedPackage {
            publisher: installed.publisher.clone(),
            name: installed.name.clone(),
            version: target.version.clone(),
            sha256: target.sha256.to_ascii_lowercase(),
            dependencies: Vec::new(),
            conflicts: Vec::new(),
            runtime_requires: Vec::new(),
            provides: Vec::new(),
        },
    )
    .with_context(|| {
        format!(
            "the signed release metadata for {reference} {} was not cached, so it cannot be verified offline",
            target.version
        )
    })?;
    Ok(RollbackPlan {
        current: HistoryVersion {
            version: installed.version.clone(),
            sha256: installed.sha256.clone(),
        },
        target,
        artifact,
        release,
    })
}

/// The installed packages that can currently be switched back, with the
/// version each would switch to.
fn available_rollbacks(root: &Path) -> Result<Vec<(InstalledPackage, HistoryVersion)>> {
    Ok(installed_packages(Some(root))?
        .into_iter()
        .filter_map(|installed| {
            let plan = plan_rollback(root, &installed).ok()?;
            Some((installed, plan.target))
        })
        .collect())
}

/// Switches `package` back to the version it replaced. Returns (from, to).
fn rollback_package_at(
    package: &str,
    store: Option<&Path>,
    user: bool,
    allowed_capabilities: &[String],
) -> Result<(HistoryVersion, HistoryVersion)> {
    let (publisher, name) = split_package_reference(package)?;
    let root = install_paths(store, user).0;
    let installed = installed_packages(Some(&root))?;
    let current = installed
        .iter()
        .find(|candidate| candidate.publisher == publisher && candidate.name == name)
        .with_context(|| format!("package {package} is not installed"))?;
    let plan = plan_rollback(&root, current)?;
    let target_version = Version::parse(&plan.target.version)
        .with_context(|| format!("recorded version {} is not SemVer", plan.target.version))?;
    // Never break something that depends on the version being left behind.
    for other in &installed {
        for dependency in &other.dependencies {
            if dependency.name == name
                && dependency
                    .publisher
                    .as_deref()
                    .is_none_or(|dependency_publisher| dependency_publisher == publisher)
                && VersionReq::parse(&dependency.requirement)
                    .is_ok_and(|requirement| !requirement.matches(&target_version))
            {
                bail!(
                    "cannot roll back {package} to {}: {}/{} requires {}",
                    plan.target.version,
                    display_publisher(&other.publisher),
                    other.name,
                    dependency.requirement
                );
            }
        }
    }
    // Install from a private copy: the normal install path copies the archive
    // into the package directory, which here is where it already lives.
    let staging = root
        .join("rollback-staging")
        .join(std::process::id().to_string());
    fs::create_dir_all(&staging)?;
    let result = (|| -> Result<()> {
        let staged = staging.join(
            plan.artifact
                .file_name()
                .context("archive has no filename")?,
        );
        fs::copy(&plan.artifact, &staged)?;
        let manifest = manifest_from_release(&plan.release, &staged, &plan.target.sha256)?;
        install_with_history_at(
            &manifest,
            &staging.join("manifest.json"),
            store,
            None,
            user,
            allowed_capabilities,
            Some("rollback"),
        )?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&staging);
    result?;
    Ok((plan.current, plan.target))
}

#[cfg(test)]
mod tests {
    #[test]
    fn publish_with_an_artifact_url_skips_the_default_blossom_servers() {
        let mut config = Config::default();
        config.apply_defaults();
        assert!(config.blossom_defaulted);
        let url = vec!["https://example.com/a.npk".to_owned()];
        assert!(publish_servers(vec![], &url, &config).is_empty());
        // Without a hosted artifact the defaults still apply.
        assert!(!publish_servers(vec![], &[], &config).is_empty());
        // A server named on the command line is always used.
        assert_eq!(
            publish_servers(vec!["https://b.example".into()], &url, &config),
            ["https://b.example"]
        );
        // So is one the user configured.
        let mut configured = Config::default();
        configured.storage.blossom = vec!["https://c.example".into()];
        configured.apply_defaults();
        assert_eq!(
            publish_servers(vec![], &url, &configured),
            ["https://c.example"]
        );
    }

    use super::*;
    use tempfile::tempdir;

    #[test]
    fn artifact_download_targets_tries_each_url_directly_and_as_a_blossom_origin() {
        let targets = artifact_download_targets(&[
            "https://cdn.example/releases/hello-1.0.0.npk".to_string(),
            "https://blossom.example/".to_string(),
        ]);
        assert_eq!(targets.len(), 4);
        match &targets[0] {
            DownloadTarget::Direct(url) => {
                assert_eq!(url.as_str(), "https://cdn.example/releases/hello-1.0.0.npk")
            }
            DownloadTarget::BlossomOrigin(_) => panic!("expected a Direct target first"),
        }
        match &targets[1] {
            DownloadTarget::BlossomOrigin(url) => assert_eq!(url.as_str(), "https://cdn.example/"),
            DownloadTarget::Direct(_) => panic!("expected a BlossomOrigin target second"),
        }
        match &targets[2] {
            DownloadTarget::Direct(url) => assert_eq!(url.as_str(), "https://blossom.example/"),
            DownloadTarget::BlossomOrigin(_) => panic!("expected a Direct target third"),
        }
        match &targets[3] {
            DownloadTarget::BlossomOrigin(url) => {
                assert_eq!(url.as_str(), "https://blossom.example/")
            }
            DownloadTarget::Direct(_) => panic!("expected a BlossomOrigin target fourth"),
        }
    }

    #[test]
    fn artifact_download_targets_skips_an_unparseable_url_but_keeps_the_rest() {
        let targets = artifact_download_targets(&[
            "not a url".to_string(),
            "https://cdn.example/a.npk".to_string(),
        ]);
        assert_eq!(targets.len(), 2);
        assert!(
            matches!(&targets[0], DownloadTarget::Direct(url) if url.as_str() == "https://cdn.example/a.npk")
        );
    }

    #[test]
    fn artifact_download_targets_of_no_urls_is_empty() {
        assert!(artifact_download_targets(&[]).is_empty());
    }

    #[test]
    fn sign_artifact_event_emits_one_url_tag_per_candidate_location() -> Result<()> {
        let keys = Keys::parse(&"22".repeat(32))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "a".repeat(64),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let urls = vec![
            "https://blossom.example/a".to_string(),
            "https://raw.githubusercontent.com/owner/repo/main/hello-1.0.0.npk".to_string(),
        ];
        let event = sign_artifact_event(&manifest, &urls, 42, &keys)?;
        let found: Vec<&str> = event
            .tags
            .iter()
            .filter(|tag| tag.kind() == "url")
            .filter_map(Tag::content)
            .collect();
        assert_eq!(found, urls.iter().map(String::as_str).collect::<Vec<_>>());
        validate_artifact_event(&event, &keys.public_key(), &manifest.sha256)?;
        Ok(())
    }

    #[test]
    fn hashes_and_installs_verified_artifact() -> Result<()> {
        let dir = tempdir()?;
        let artifact = dir.path().join("hello.tar.gz");
        fs::write(&artifact, b"hello npack")?;
        let manifest_path = dir.path().join("hello.npack.json");
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.tar.gz".into(),
            sha256: hash_file(&artifact)?,
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "opaque".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        verify_manifest(&manifest, &manifest_path)?;
        let store = dir.path().join("store");
        let installed = install(&manifest, &manifest_path, Some(&store))?;
        assert_eq!(installed_packages(Some(&store))?.len(), 1);
        assert!(installed.artifact.exists());
        remove_package("npub1test/hello", Some(&store))?;
        assert!(installed_packages(Some(&store))?.is_empty());
        assert!(!installed.artifact.exists());
        Ok(())
    }

    #[test]
    fn staged_install_cleans_backups_after_success() -> Result<()> {
        let dir = tempdir()?;
        let staging = dir.path().join("staging");
        fs::create_dir_all(staging.join("var/www/app"))?;
        fs::write(staging.join("var/www/app/hello.txt"), b"new contents")?;
        let prefix = dir.path().join("prefix");
        fs::create_dir_all(prefix.join("var/www/app"))?;
        fs::write(prefix.join("var/www/app/hello.txt"), b"old")?;
        let entries = vec![PathBuf::from("var/www/app/hello.txt")];
        let installed = install_staged_npk(&staging, &prefix, &entries)?;
        assert_eq!(installed, vec![prefix.join("var/www/app/hello.txt")]);
        assert!(!staging.join(".npack-backups").exists());
        assert_eq!(
            fs::read(prefix.join("var/www/app/hello.txt"))?,
            b"new contents"
        );
        Ok(())
    }

    #[test]
    fn desktop_cache_refreshes_follow_the_installed_prefix() -> Result<()> {
        let dir = tempdir()?;
        let prefix = dir.path();
        assert!(desktop_cache_refreshes(prefix).is_empty());

        // A launcher directory asks for a MIME and desktop-database rewrite.
        fs::create_dir_all(prefix.join("share/applications"))?;
        let refreshes = desktop_cache_refreshes(prefix);
        assert_eq!(refreshes.len(), 1);
        assert_eq!(refreshes[0].program, "update-desktop-database");
        assert_eq!(
            refreshes[0].arguments,
            vec![prefix.join("share/applications").into_os_string()]
        );

        // An icon theme without index.theme has no cache to rewrite.
        fs::create_dir_all(prefix.join("share/icons/hicolor"))?;
        assert_eq!(desktop_cache_refreshes(prefix).len(), 1);
        fs::write(
            prefix.join("share/icons/hicolor/index.theme"),
            b"[Icon Theme]\nName=Hicolor\n",
        )?;
        let refreshes = desktop_cache_refreshes(prefix);
        assert_eq!(refreshes.len(), 2);
        assert_eq!(refreshes[1].program, "gtk-update-icon-cache");
        assert_eq!(
            refreshes[1].arguments,
            vec![
                std::ffi::OsString::from("--force"),
                std::ffi::OsString::from("--quiet"),
                prefix.join("share/icons/hicolor").into_os_string(),
            ]
        );
        Ok(())
    }

    #[test]
    fn install_refuses_to_run_while_another_transaction_holds_the_store_lock() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        let held = StoreTransaction::begin(
            &store,
            "install",
            "pub/pkg",
            &store.join("packages/pub/pkg/1.0.0"),
        )?;
        let blocked = StoreTransaction::begin(
            &store,
            "install",
            "pub/other",
            &store.join("packages/pub/other/1.0.0"),
        );
        let error = blocked.map(|_| ()).unwrap_err();
        assert!(error.to_string().contains("already in progress"));
        held.commit()?;
        Ok(())
    }

    #[test]
    fn recovers_an_interrupted_transaction_left_by_a_dead_process() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        fs::create_dir_all(&store)?;
        fs::write(
            store.join("installed.json"),
            serde_json::to_vec(&Vec::<InstalledPackage>::new())?,
        )?;
        fs::copy(
            store.join("installed.json"),
            installed_json_backup_path(&store),
        )?;

        // A pid this unlikely to be alive stands in for a process that was
        // killed mid-transaction, leaving its lock, journal, and backup
        // behind alongside a partially written package directory.
        let dead_pid = 999_999u32;
        fs::write(store_lock_path(&store), dead_pid.to_string())?;
        let orphan_dir = store.join("packages/pub/orphan/1.0.0");
        fs::create_dir_all(&orphan_dir)?;
        fs::write(orphan_dir.join("marker"), b"junk")?;
        fs::write(
            store.join("installed.json"),
            serde_json::to_vec(&vec![InstalledPackage {
                publisher: "pub".into(),
                name: "orphan".into(),
                version: "1.0.0".into(),
                sha256: "0".repeat(64),
                artifact: orphan_dir.join("marker"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec![],
                provides: vec![],
            }])?,
        )?;
        let journal = TransactionJournal {
            pid: dead_pid,
            operation: "install".into(),
            package: "pub/orphan".into(),
            package_dir: orphan_dir.clone(),
            package_dir_pre_existed: false,
        };
        fs::write(
            transaction_journal_path(&store),
            serde_json::to_vec_pretty(&journal)?,
        )?;

        let lock_path = acquire_store_lock(&store)?;

        assert!(!orphan_dir.exists());
        assert!(installed_packages(Some(&store))?.is_empty());
        assert!(!transaction_journal_path(&store).exists());
        assert!(!installed_json_backup_path(&store).exists());

        fs::remove_file(lock_path)?;
        Ok(())
    }

    #[test]
    fn verifies_installed_artifacts_and_files() -> Result<()> {
        let dir = tempdir()?;
        let artifact = dir.path().join("hello.bin");
        fs::write(&artifact, b"hello npack")?;
        let manifest_path = dir.path().join("hello.json");
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "pub".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.bin".into(),
            sha256: hash_file(&artifact)?,
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "opaque".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        let store = dir.path().join("store");
        install(&manifest, &manifest_path, Some(&store))?;
        verify_installed(Some(&store), false)?;
        let lock_path = dir.path().join("npack.lock.json");
        write_lockfile(&lock_path, &store, &["pub/hello".into()])?;
        let lockfile: Lockfile = serde_json::from_slice(&fs::read(lock_path)?)?;
        assert_eq!(lockfile.version, 1);
        assert_eq!(lockfile.packages[0].sha256, manifest.sha256);
        verify_locked_install(&lockfile, &store)?;
        fs::write(
            store.join("packages/pub/hello/1.0.0/hello.bin"),
            b"tampered",
        )?;
        assert!(verify_installed(Some(&store), false).is_err());
        Ok(())
    }

    #[test]
    fn removes_files_created_outside_the_package_directory() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        let package_dir = store.join("packages/pub/service/1.0.0");
        fs::create_dir_all(&package_dir)?;
        let service = dir.path().join("hello.service");
        fs::write(&service, b"[Unit]\nDescription=hello\n")?;
        let installed = InstalledPackage {
            publisher: "pub".into(),
            name: "service".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: package_dir.join("service.npk"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![service.clone()],
            runtime_requires: vec![],
            provides: vec![],
        };
        fs::create_dir_all(&store)?;
        fs::write(
            store.join("installed.json"),
            serde_json::to_vec(&[installed])?,
        )?;

        remove_package("pub/service", Some(&store))?;

        assert!(!service.exists());
        assert!(!package_dir.exists());
        Ok(())
    }

    #[test]
    fn refuses_overwriting_another_packages_file() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("bin/hello");
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, b"owned")?;
        let installed = InstalledPackage {
            publisher: "other".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: dir.path().join("artifact.npk"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![path.clone()],
            runtime_requires: vec![],
            provides: vec![],
        };
        let error = ensure_install_paths_available(
            &[path],
            &[installed],
            "new-publisher",
            "hello",
            "2.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("unowned installed file"));
        Ok(())
    }

    #[test]
    fn rolls_back_partial_host_materialization() -> Result<()> {
        let dir = tempdir()?;
        let staging = dir.path().join("staging");
        fs::create_dir_all(staging.join("bin"))?;
        fs::write(staging.join("bin/one"), b"one")?;
        let prefix = dir.path().join("prefix");
        let error = install_staged_npk(
            &staging,
            &prefix,
            &[
                PathBuf::from("bin"),
                PathBuf::from("bin/one"),
                PathBuf::from("bin/missing"),
            ],
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("No such file") || error.to_string().contains("not found")
        );
        assert!(!prefix.join("bin/one").exists());
        assert!(!prefix.join("bin").exists());
        Ok(())
    }

    #[test]
    fn removal_preserves_files_owned_by_another_package() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        let shared = dir.path().join("bin/shared");
        fs::create_dir_all(shared.parent().unwrap())?;
        fs::write(&shared, b"shared")?;
        let packages = vec![
            InstalledPackage {
                publisher: "pub".into(),
                name: "first".into(),
                version: "1.0.0".into(),
                sha256: "00".repeat(32),
                artifact: store.join("first"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![shared.clone()],
                runtime_requires: vec![],
                provides: vec![],
            },
            InstalledPackage {
                publisher: "pub".into(),
                name: "second".into(),
                version: "1.0.0".into(),
                sha256: "11".repeat(32),
                artifact: store.join("second"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![shared.clone()],
                runtime_requires: vec![],
                provides: vec![],
            },
        ];
        fs::create_dir_all(&store)?;
        fs::write(store.join("installed.json"), serde_json::to_vec(&packages)?)?;

        remove_package("pub/first", Some(&store))?;

        assert!(shared.exists());
        Ok(())
    }

    #[test]
    fn reinstall_removes_stale_files() -> Result<()> {
        let dir = tempdir()?;
        let stale = dir.path().join("bin/stale");
        let current = dir.path().join("bin/current");
        fs::create_dir_all(stale.parent().unwrap())?;
        fs::write(&stale, b"stale")?;
        fs::write(&current, b"current")?;
        let previous = InstalledPackage {
            publisher: "pub".into(),
            name: "app".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: dir.path().join("artifact"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![stale.clone(), current.clone()],
            runtime_requires: vec![],
            provides: vec![],
        };
        let replacement = InstalledPackage {
            files: vec![current.clone()],
            ..previous.clone()
        };
        remove_stale_files(&[previous], &replacement)?;
        assert!(!stale.exists());
        assert!(current.exists());
        Ok(())
    }

    #[test]
    fn upgrade_replaces_previous_version_and_files() -> Result<()> {
        let dir = tempdir()?;
        let old_file = dir.path().join("bin/old");
        let shared_file = dir.path().join("bin/app");
        let new_file = dir.path().join("bin/new");
        fs::create_dir_all(old_file.parent().unwrap())?;
        fs::write(&old_file, b"old")?;
        fs::write(&shared_file, b"v1")?;
        fs::write(&new_file, b"new")?;

        let previous = InstalledPackage {
            publisher: "pub".into(),
            name: "app".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: dir.path().join("old.npk"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![old_file.clone(), shared_file.clone()],
            runtime_requires: vec![],
            provides: vec![],
        };
        let replacement = InstalledPackage {
            publisher: "pub".into(),
            name: "app".into(),
            version: "2.0.0".into(),
            sha256: "11".repeat(32),
            artifact: dir.path().join("new.npk"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![shared_file.clone(), new_file.clone()],
            runtime_requires: vec![],
            provides: vec![],
        };

        remove_stale_files(&[previous], &replacement)?;
        assert!(!old_file.exists());
        assert!(shared_file.exists());
        assert!(new_file.exists());
        Ok(())
    }

    #[test]
    fn rejects_tampered_artifact() -> Result<()> {
        let dir = tempdir()?;
        let artifact = dir.path().join("app.bin");
        fs::write(&artifact, b"original")?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "app".into(),
            version: "1.0.0".into(),
            artifact: "app.bin".into(),
            sha256: hash_file(&artifact)?,
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "opaque".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(&artifact, b"tampered")?;
        assert!(verify_manifest(&manifest, &dir.path().join("manifest.json")).is_err());
        Ok(())
    }

    #[test]
    fn creates_signed_release_event() -> Result<()> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.tar.gz".into(),
            sha256: "00".repeat(32),
            dependencies: vec![Dependency {
                publisher: None,
                name: "libfoo".into(),
                requirement: ">=2".into(),
            }],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: Some(format!("30617:{}:hello", "11".repeat(32))),
            commit: Some("commit-sha".into()),
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "tar.zst".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let event = sign_release_event(&manifest, &"11".repeat(32), 1_700_000_000)?;
        assert_eq!(event.kind.as_u16(), 9900);
        assert_eq!(event.created_at.as_secs(), 1_700_000_000);
        assert_eq!(event.pubkey.to_hex().len(), 64);
        assert_eq!(event.id.to_hex().len(), 64);
        assert_eq!(event.sig.to_string().len(), 128);
        assert!(event.verify().is_ok());
        assert!(serde_json::to_string(&event.tags)?.contains("libfoo"));
        verify_release_event(&event, &manifest)?;
        let cache_root = tempdir()?;
        cache_release(cache_root.path(), &event)?;
        let locked = LockedPackage {
            publisher: event.pubkey.to_hex(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            sha256: manifest.sha256.clone(),
            dependencies: manifest.dependencies.clone(),
            conflicts: vec![],
            runtime_requires: vec![],
            provides: vec![],
        };
        assert_eq!(
            load_cached_release(cache_root.path(), &locked)?.id,
            event.id
        );
        let mut changed_manifest = manifest.clone();
        changed_manifest.dependencies.clear();
        assert!(verify_release_event(&event, &changed_manifest).is_err());
        let mut malformed = event.clone();
        malformed.tags.push(Tag::parse(vec![
            "depends".to_owned(),
            "malformed".to_owned(),
        ])?);
        assert!(
            manifest_from_release(&malformed, Path::new("artifact"), &manifest.sha256).is_err()
        );
        let mut duplicate = event.clone();
        duplicate
            .tags
            .push(Tag::parse(vec!["version".to_owned(), "9.9.9".to_owned()])?);
        assert!(
            manifest_from_release(&duplicate, Path::new("artifact"), &manifest.sha256).is_err()
        );
        Ok(())
    }

    fn sample_release_event(secret_hex: &str, name: &str, version: &str) -> Result<Event> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: Keys::parse(secret_hex)?.public_key().to_hex(),
            name: name.into(),
            version: version.into(),
            artifact: format!("{name}-{version}.tar.gz").into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "tar.zst".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        sign_release_event(&manifest, secret_hex, 1_700_000_000)
    }

    fn sample_release_event_with_platforms(
        secret_hex: &str,
        name: &str,
        version: &str,
        platforms: &[&str],
    ) -> Result<Event> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: Keys::parse(secret_hex)?.public_key().to_hex(),
            name: name.into(),
            version: version.into(),
            artifact: format!("{name}-{version}.tar.gz").into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "tar.zst".into(),
            platforms: platforms.iter().map(|p| (*p).to_owned()).collect(),
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        sign_release_event(&manifest, secret_hex, 1_700_000_000)
    }

    #[test]
    fn select_release_prefers_the_target_platform_and_keeps_neutral_releases() -> Result<()> {
        let secret = "11".repeat(32);
        let releases = vec![
            sample_release_event_with_platforms(&secret, "hello", "2.0.0", &["desktop"])?,
            sample_release_event_with_platforms(&secret, "hello", "1.5.0", &["omamobile"])?,
            sample_release_event(&secret, "hello", "1.2.0")?,
        ];
        let pick = |platform| {
            select_release(
                releases.clone(),
                &[],
                "hello",
                None,
                None,
                &[],
                None,
                "linux",
                "x86_64",
                platform,
            )
        };
        assert_eq!(
            pick(Some("omamobile"))
                .and_then(|event| tag_value(&event, "version").map(str::to_owned)),
            Some("1.5.0".to_owned())
        );
        assert_eq!(
            pick(Some("desktop")).and_then(|event| tag_value(&event, "version").map(str::to_owned)),
            Some("2.0.0".to_owned())
        );
        assert_eq!(
            pick(None).and_then(|event| tag_value(&event, "version").map(str::to_owned)),
            Some("2.0.0".to_owned())
        );
        Ok(())
    }

    #[test]
    fn catalogue_updates_skip_other_platforms_but_keep_neutral_releases() -> Result<()> {
        let secret = "11".repeat(32);
        let publisher = Keys::parse(&secret)?.public_key().to_hex();
        let installed = |name: &str| InstalledPackage {
            publisher: publisher.clone(),
            name: name.into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: PathBuf::from("artifact"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![],
            runtime_requires: vec![],
            provides: vec![],
        };
        let catalogue = Catalogue {
            created_at: 0,
            releases: vec![
                sample_release_event_with_platforms(&secret, "hello", "2.0.0", &["desktop"])?,
                sample_release_event_with_platforms(&secret, "hello", "1.5.0", &["omamobile"])?,
                sample_release_event_with_platforms(&secret, "neutral", "2.0.0", &[])?,
            ],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        let statuses = catalogue_updates(
            &catalogue,
            &[installed("hello"), installed("neutral")],
            "linux",
            "x86_64",
            Some("omamobile"),
        );
        assert_eq!(statuses[0].available_version.as_deref(), Some("1.5.0"));
        assert_eq!(statuses[1].available_version.as_deref(), Some("2.0.0"));

        let statuses = catalogue_updates(
            &catalogue,
            &[installed("hello")],
            "linux",
            "x86_64",
            Some("desktop"),
        );
        assert_eq!(statuses[0].available_version.as_deref(), Some("2.0.0"));
        Ok(())
    }

    #[test]
    fn platform_tags_round_trip_and_reject_bad_values() -> Result<()> {
        let secret = "11".repeat(32);
        let mut manifest = Manifest {
            app: AppMetadata::default(),
            publisher: Keys::parse(&secret)?.public_key().to_hex(),
            name: "phone-app".into(),
            version: "1.0.0".into(),
            artifact: "phone-app.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("11".repeat(32)),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "aarch64".into(),
            format: "npk".into(),
            platforms: vec!["omamobile".into(), "omarchy".into()],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let event = sign_release_event(&manifest, &secret, 1_700_000_000)?;
        assert_eq!(
            event
                .tags
                .iter()
                .filter(|tag| tag.kind() == "platform")
                .filter_map(Tag::content)
                .collect::<Vec<_>>(),
            ["omamobile", "omarchy"]
        );
        assert!(release_event_is_v1(&event));
        let parsed = manifest_from_release(&event, Path::new("phone-app.npk"), &manifest.sha256)?;
        assert_eq!(parsed.platforms, ["omamobile", "omarchy"]);
        verify_release_event(&event, &manifest)?;

        // A malformed platform tag makes the release invalid.
        let mut bad = event.clone();
        bad.tags.push(Tag::parse(vec![
            "platform".to_owned(),
            "not a platform!".to_owned(),
        ])?);
        assert!(!release_event_is_v1(&bad));
        assert!(manifest_from_release(&bad, Path::new("phone-app.npk"), &manifest.sha256).is_err());

        // A manifest whose platforms do not match the event is refused.
        manifest.platforms = vec!["omamobile".into()];
        assert!(verify_release_event(&event, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn catalogue_updates_find_the_newest_release_from_the_installed_publisher() -> Result<()> {
        let secret = "11".repeat(32);
        let publisher = Keys::parse(&secret)?.public_key().to_hex();
        let other = "22".repeat(32);
        let installed = |name: &str, version: &str| InstalledPackage {
            publisher: publisher.clone(),
            name: name.into(),
            version: version.into(),
            sha256: "00".repeat(32),
            artifact: PathBuf::from("artifact"),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![],
            runtime_requires: vec![],
            provides: vec![],
        };
        let v2 = sample_release_event(&secret, "hello", "2.0.0")?;
        let v3 = sample_release_event(&secret, "hello", "3.0.0")?;
        let catalogue = Catalogue {
            created_at: 0,
            releases: vec![
                sample_release_event(&secret, "hello", "1.0.0")?,
                v2.clone(),
                v3.clone(),
                // Another publisher's newer package of the same name is not an update.
                sample_release_event(&other, "hello", "9.0.0")?,
                sample_release_event(&secret, "current", "1.0.0")?,
            ],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        let statuses = catalogue_updates(
            &catalogue,
            &[installed("hello", "1.0.0"), installed("current", "1.0.0")],
            "linux",
            "x86_64",
            None,
        );
        assert_eq!(statuses[0].available_version.as_deref(), Some("3.0.0"));
        assert_eq!(statuses[1].available_version, None);

        // A revoked newest release falls back to the next one.
        let revoked = Catalogue {
            revocations: vec![sign_revocation_event(&v3, &secret, "bad", 1_700_000_001)?],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
            ..catalogue
        };
        let statuses = catalogue_updates(
            &revoked,
            &[installed("hello", "1.0.0")],
            "linux",
            "x86_64",
            None,
        );
        assert_eq!(statuses[0].available_version.as_deref(), Some("2.0.0"));
        // Nothing for a different platform.
        let statuses = catalogue_updates(
            &revoked,
            &[installed("hello", "1.0.0")],
            "macos",
            "aarch64",
            None,
        );
        assert_eq!(statuses[0].available_version, None);
        Ok(())
    }

    #[test]
    fn catalogue_round_trips_through_save_and_load() -> Result<()> {
        let dir = tempdir()?;
        let event = sample_release_event(&"11".repeat(32), "hello", "1.0.0")?;
        let catalogue = Catalogue {
            created_at: 1_700_000_000,
            releases: vec![event.clone()],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        save_catalogue(dir.path(), &catalogue)?;
        assert!(load_catalogue(dir.path().join("nonexistent").as_path())?.is_none());
        let loaded = load_catalogue(dir.path())?.context("expected a catalogue")?;
        assert_eq!(loaded.created_at, 1_700_000_000);
        assert_eq!(loaded.releases.len(), 1);
        assert_eq!(loaded.releases[0].id, event.id);
        Ok(())
    }

    #[test]
    fn catalogue_entries_lists_every_version_newest_first_and_marks_revoked() -> Result<()> {
        let secret = "11".repeat(32);
        let publisher = Keys::parse(&secret)?.public_key().to_hex();
        let v1 = sample_release_event(&secret, "hello", "1.0.0")?;
        let v2 = sample_release_event(&secret, "hello", "2.0.0")?;
        let revocation = sign_revocation_event(&v1, &secret, "superseded", 1_700_000_001)?;
        let catalogue = Catalogue {
            created_at: 0,
            releases: vec![v1.clone(), v2.clone()],
            revocations: vec![revocation],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };

        let entries = catalogue_entries_for(&catalogue, None, "hello");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].version.to_string(), "2.0.0");
        assert!(!entries[0].revoked);
        assert_eq!(entries[1].version.to_string(), "1.0.0");
        assert!(entries[1].revoked);

        assert!(catalogue_entries_for(&catalogue, Some("not-the-publisher"), "hello").is_empty());
        assert_eq!(
            catalogue_entries_for(&catalogue, Some(&publisher), "hello").len(),
            2
        );
        assert!(catalogue_entries_for(&catalogue, None, "nonexistent").is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn search_matching_releases_reads_the_local_catalogue_by_default() -> Result<()> {
        let dir = tempdir()?;
        let secret = "11".repeat(32);
        let event = sample_release_event(&secret, "hello", "1.0.0")?;
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 0,
                releases: vec![event.clone()],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;

        let results =
            search_matching_releases("hello", &[], &[], None, false, false, dir.path()).await?;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].release_event_id, event.id.to_hex());

        assert!(
            search_matching_releases("nomatch", &[], &[], None, false, false, dir.path())
                .await?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn search_matching_releases_errors_without_a_catalogue_or_relays() -> Result<()> {
        let dir = tempdir()?;
        let error = search_matching_releases("hello", &[], &[], None, false, false, dir.path())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("npack refresh"));

        let error = search_matching_releases("hello", &[], &[], None, true, false, dir.path())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no relays configured"));
        Ok(())
    }

    #[test]
    fn validates_nip34_repository_references() -> Result<()> {
        let publisher = "11".repeat(32);
        validate_repo_reference(&format!("30617:{publisher}:npack"))?;
        assert!(validate_repo_reference("30617:not-a-key:npack").is_err());
        assert!(validate_repo_reference(&format!("30617:{publisher}:../npack")).is_err());
        Ok(())
    }

    #[test]
    fn validates_nip94_artifact_events() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let event = sign_artifact_event(
            &manifest,
            &["https://blob.example/00".to_string()],
            1,
            &keys,
        )?;
        validate_artifact_event(&event, &keys.public_key(), &manifest.sha256)?;
        Ok(())
    }

    #[test]
    fn resolves_manifest_from_verified_release_and_artifact_events() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "ab".repeat(32),
            dependencies: vec![Dependency {
                publisher: None,
                name: "libfoo".into(),
                requirement: ">=2.0.0".into(),
            }],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let artifact_event = sign_artifact_event(
            &manifest,
            &["https://blossom.example/artifact".to_string()],
            42,
            &keys,
        )?;
        let mut release_manifest = manifest.clone();
        release_manifest.artifact_event = Some(artifact_event.id.to_hex());
        let release = sign_release_event(&release_manifest, &"11".repeat(32), 1_700_000_000)?;

        let (sha256, resolved) = resolved_manifest(&release, &artifact_event)?;
        assert_eq!(sha256, manifest.sha256);
        assert_eq!(resolved.publisher, keys.public_key().to_hex());
        assert_eq!(resolved.name, "hello");
        assert_eq!(resolved.version, "1.0.0");
        assert_eq!(resolved.dependencies, manifest.dependencies);
        Ok(())
    }

    #[test]
    fn local_resolve_uses_catalogue_and_cached_artifact_without_relays() -> Result<()> {
        let secret = "11".repeat(32);
        let keys = Keys::parse(&secret)?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "ab".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let artifact_event = sign_artifact_event(
            &manifest,
            &["https://blossom.example/artifact".to_string()],
            42,
            &keys,
        )?;
        let mut release_manifest = manifest.clone();
        release_manifest.artifact_event = Some(artifact_event.id.to_hex());
        let release = sign_release_event(&release_manifest, &secret, 1_700_000_000)?;
        let dir = tempfile::tempdir()?;
        let catalogue = |revocations| Catalogue {
            created_at: 1,
            releases: vec![release.clone()],
            revocations,
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        let resolve = || {
            resolve_release_locally(
                dir.path(),
                dir.path(),
                "hello",
                None,
                None,
                &[],
                "linux",
                "x86_64",
                None,
            )
        };

        // No catalogue, and a catalogue without the cached artifact event, both
        // fall back to the relays.
        assert!(resolve().is_none());
        save_catalogue(dir.path(), &catalogue(vec![]))?;
        assert!(resolve().is_none());

        cache_artifact(dir.path(), &artifact_event)?;
        let resolved = resolve().context("expected a local resolve")?;
        assert_eq!(resolved.name, "hello");
        assert_eq!(resolved.release_event_id, release.id.to_hex());
        assert_eq!(resolved.artifact_event_id, artifact_event.id.to_hex());
        assert_eq!(resolved.artifact_urls, ["https://blossom.example/artifact"]);

        // A revoked release is never served from the catalogue.
        let revocation = sign_revocation_event(&release, &secret, "bad", 1_700_000_100)?;
        save_catalogue(dir.path(), &catalogue(vec![revocation]))?;
        assert!(resolve().is_none());
        Ok(())
    }

    #[test]
    fn select_release_still_rejects_a_tampered_event_after_the_cheap_filters() -> Result<()> {
        let secret = "11".repeat(32);
        let good = sample_release_event(&secret, "hello", "1.0.0")?;
        let newer = sample_release_event(&secret, "hello", "2.0.0")?;
        // Same id and signature, but the content no longer matches them.
        let mut tampered = newer.clone();
        tampered
            .tags
            .push(Tag::parse(vec!["note".to_owned(), "changed".to_owned()])?);
        let other = sample_release_event(&secret, "other", "9.0.0")?;
        let pick = |events: Vec<Event>| {
            select_release(
                events,
                &[],
                "hello",
                None,
                None,
                &[],
                None,
                "linux",
                "x86_64",
                None,
            )
        };
        assert_eq!(
            pick(vec![good.clone(), tampered, other.clone()]),
            Some(good)
        );
        assert_eq!(pick(vec![other]), None);
        Ok(())
    }

    fn recipe_manifest(keys: &Keys, kind: Option<&str>) -> Manifest {
        Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "fptn".into(),
            version: "1.0.0".into(),
            artifact: "fptn.npk".into(),
            sha256: "ab".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "any".into(),
            arch: "any".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: kind.map(str::to_owned),
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        }
    }

    #[test]
    fn kind_tag_round_trips_through_release_event() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let manifest = recipe_manifest(&keys, Some("nix-recipe"));
        let artifact_event =
            sign_artifact_event(&manifest, &["https://b.example/a".to_string()], 42, &keys)?;
        let mut release_manifest = manifest.clone();
        release_manifest.artifact_event = Some(artifact_event.id.to_hex());
        let release = sign_release_event(&release_manifest, &"11".repeat(32), 1_700_000_000)?;
        assert_eq!(tag_value(&release, "kind"), Some("nix-recipe"));
        assert!(release_event_is_v1(&release));
        let (_, resolved) = resolved_manifest(&release, &artifact_event)?;
        assert_eq!(resolved.kind.as_deref(), Some("nix-recipe"));

        let mut plain = recipe_manifest(&keys, None);
        plain.artifact_event = Some(artifact_event.id.to_hex());
        let plain_release = sign_release_event(&plain, &"11".repeat(32), 1_700_000_000)?;
        assert_eq!(tag_value(&plain_release, "kind"), None);
        Ok(())
    }

    #[test]
    fn rejects_malformed_kind_and_duplicate_kind_tags() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        assert!(
            validate_manifest_metadata(&recipe_manifest(&keys, Some("Nix Recipe")), false).is_err()
        );
        assert!(validate_manifest_metadata(&recipe_manifest(&keys, Some("")), false).is_err());
        assert!(
            validate_manifest_metadata(&recipe_manifest(&keys, Some("nix-recipe")), false).is_ok()
        );

        let mut manifest = recipe_manifest(&keys, Some("nix-recipe"));
        manifest.artifact_event = Some("cd".repeat(32));
        let release = sign_release_event(&manifest, &"11".repeat(32), 1_700_000_000)?;
        let mut tags = release.tags.to_vec();
        tags.push(Tag::parse(["kind", "other"])?);
        let duplicated = EventBuilder::new(Kind::Custom(RELEASE_KIND), "")
            .tags(tags)
            .finalize(&keys)?;
        assert!(!release_event_is_v1(&duplicated));
        Ok(())
    }

    #[test]
    fn fork_of_tag_round_trips_and_is_validated() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let mut manifest = recipe_manifest(&keys, Some("nix-recipe"));
        manifest.artifact_event = Some("cd".repeat(32));
        manifest.fork_of = Some(ForkOf {
            publisher: "22".repeat(32),
            name: "fptn".into(),
            release: "ab".repeat(32),
        });
        validate_manifest_metadata(&manifest, false)?;
        let release = sign_release_event(&manifest, &"11".repeat(32), 1_700_000_000)?;
        assert!(release_event_is_v1(&release));
        let parsed = manifest_from_release(&release, Path::new("a"), &manifest.sha256)?;
        assert_eq!(parsed.fork_of, manifest.fork_of);

        for bad in [
            ForkOf {
                publisher: "zz".into(),
                ..manifest.fork_of.clone().unwrap()
            },
            ForkOf {
                name: "../x".into(),
                ..manifest.fork_of.clone().unwrap()
            },
            ForkOf {
                release: "nothex".into(),
                ..manifest.fork_of.clone().unwrap()
            },
        ] {
            let mut m = manifest.clone();
            m.fork_of = Some(bad);
            assert!(validate_manifest_metadata(&m, false).is_err());
        }
        Ok(())
    }

    #[test]
    fn parses_fork_references() -> Result<()> {
        let fork = parse_fork_reference(&format!("{}/fptn@{}", "22".repeat(32), "ab".repeat(32)))?;
        assert_eq!(fork.name, "fptn");
        assert_eq!(fork.release, "ab".repeat(32));
        for bad in [
            "fptn",
            "pub/fptn",
            &format!("{}/fptn", "22".repeat(32)),
            "zz/fptn@ab",
        ] {
            assert!(parse_fork_reference(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn init_records_kind_and_fork_of() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fork = ForkOf {
            publisher: "22".repeat(32),
            name: "fptn".into(),
            release: "ab".repeat(32),
        };
        init_package(
            dir.path(),
            "fptn",
            "0.1.0",
            &"11".repeat(32),
            "any",
            "any",
            Some("nix-recipe".into()),
            Some(fork.clone()),
        )?;
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(dir.path().join(".npack/manifest.json"))?)?;
        assert_eq!(manifest.kind.as_deref(), Some("nix-recipe"));
        assert_eq!(manifest.fork_of, Some(fork));
        assert_eq!(
            (manifest.os.as_str(), manifest.arch.as_str()),
            ("any", "any")
        );

        assert!(fs::read_to_string(dir.path().join("default.nix"))?.contains("pname = \"fptn\""));

        let other = tempfile::tempdir()?;
        assert!(
            init_package(
                other.path(),
                "x",
                "0.1.0",
                "p",
                "any",
                "any",
                Some("Bad Kind".into()),
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn install_refuses_non_package_kinds() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        assert!(ensure_installable_kind(&recipe_manifest(&keys, None)).is_ok());
        assert!(ensure_installable_kind(&recipe_manifest(&keys, Some("package"))).is_ok());
        let error = ensure_installable_kind(&recipe_manifest(&keys, Some("nix-recipe")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("nix-recipe artifact"), "{error}");
        Ok(())
    }

    #[test]
    fn rejects_resolved_manifest_with_mismatched_artifact_publisher() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let other_keys = Keys::parse(&"22".repeat(32))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "ab".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let artifact_event = sign_artifact_event(
            &manifest,
            &["https://blossom.example/artifact".to_string()],
            42,
            &other_keys,
        )?;
        let mut release_manifest = manifest.clone();
        release_manifest.artifact_event = Some(artifact_event.id.to_hex());
        let release = sign_release_event(&release_manifest, &"11".repeat(32), 1_700_000_000)?;

        let error = resolved_manifest(&release, &artifact_event).unwrap_err();
        assert!(error.to_string().contains("publishers do not match"));
        Ok(())
    }

    #[test]
    fn release_matches_target_treats_any_as_wildcard() -> Result<()> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let release = sign_release_event(&manifest, &"11".repeat(32), 1)?;
        assert!(release_matches_target(&release, "linux", "x86_64"));
        assert!(!release_matches_target(&release, "macos", "x86_64"));
        assert!(!release_matches_target(&release, "linux", "aarch64"));

        let mut any_manifest = manifest;
        any_manifest.os = "any".into();
        any_manifest.arch = "any".into();
        let release = sign_release_event(&any_manifest, &"11".repeat(32), 1)?;
        assert!(release_matches_target(&release, "macos", "aarch64"));
        Ok(())
    }

    #[test]
    fn resolved_release_serializes_expected_fields() -> Result<()> {
        let resolved = ResolvedRelease {
            publisher: "pub".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            artifact_urls: vec!["https://example.com/a".into()],
            dependencies: vec![],
            conflicts: vec![],
            runtime_requires: vec![],
            provides: vec![],
            install_inputs: vec![],
            release_event_id: "release-id".into(),
            artifact_event_id: "artifact-id".into(),
            app: None,
            details: None,
            verification: VerificationResult {
                release_signature_valid: true,
                artifact_event_signature_valid: true,
                release_event_is_v1: true,
                publisher_trusted: true,
                revoked: false,
            },
        };
        let value = serde_json::to_value(&resolved)?;
        assert_eq!(value["publisher"], "pub");
        assert_eq!(value["artifact_urls"][0], "https://example.com/a");
        assert_eq!(value["verification"]["revoked"], false);
        assert_eq!(value["verification"]["publisher_trusted"], true);
        assert!(value["kind"].is_null());
        Ok(())
    }

    fn sample_resolved_release(publisher: &str, name: &str, version: &str) -> ResolvedRelease {
        ResolvedRelease {
            publisher: publisher.into(),
            name: name.into(),
            version: version.into(),
            sha256: "00".repeat(32),
            os: "any".into(),
            arch: "any".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            artifact_urls: vec![],
            dependencies: vec![],
            conflicts: vec![],
            runtime_requires: vec![],
            provides: vec![],
            install_inputs: vec![],
            release_event_id: "release-id".into(),
            artifact_event_id: "artifact-id".into(),
            app: None,
            details: None,
            verification: VerificationResult {
                release_signature_valid: true,
                artifact_event_signature_valid: true,
                release_event_is_v1: true,
                publisher_trusted: true,
                revoked: false,
            },
        }
    }

    #[tokio::test]
    async fn resolve_dependency_closure_rejects_a_cycle() -> Result<()> {
        let dir = tempdir()?;
        let client = Client::default();
        let mut state = ResolveClosureState {
            client: &client,
            root: dir.path(),
            trusted_publishers: &[],
            locked_packages: None,
            target_os: "any",
            target_arch: "any",
            platform: None,
            visiting: vec!["pub/foo".into()],
            resolved: vec![],
        };
        let error = resolve_dependency_closure(&mut state, "foo".into(), Some("pub".into()), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("dependency cycle detected"));
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dependency_closure_skips_an_already_resolved_package() -> Result<()> {
        let dir = tempdir()?;
        let client = Client::default();
        let mut state = ResolveClosureState {
            client: &client,
            root: dir.path(),
            trusted_publishers: &[],
            locked_packages: None,
            target_os: "any",
            target_arch: "any",
            platform: None,
            visiting: vec![],
            resolved: vec![sample_resolved_release("pub", "foo", "1.5.0")],
        };
        resolve_dependency_closure(
            &mut state,
            "foo".into(),
            Some("pub".into()),
            Some(">=1.0.0".into()),
        )
        .await?;
        assert_eq!(state.resolved.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dependency_closure_rejects_an_unsatisfied_already_resolved_requirement()
    -> Result<()> {
        let dir = tempdir()?;
        let client = Client::default();
        let mut state = ResolveClosureState {
            client: &client,
            root: dir.path(),
            trusted_publishers: &[],
            locked_packages: None,
            target_os: "any",
            target_arch: "any",
            platform: None,
            visiting: vec![],
            resolved: vec![sample_resolved_release("pub", "foo", "1.5.0")],
        };
        let error = resolve_dependency_closure(
            &mut state,
            "foo".into(),
            Some("pub".into()),
            Some(">=2.0.0".into()),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("does not satisfy requirement"));
        Ok(())
    }

    #[tokio::test]
    async fn resolve_dependency_closure_requires_a_lockfile_entry() -> Result<()> {
        let dir = tempdir()?;
        let client = Client::default();
        let lockfile = Lockfile {
            version: 1,
            packages: vec![],
        };
        let mut state = ResolveClosureState {
            client: &client,
            root: dir.path(),
            trusted_publishers: &[],
            locked_packages: Some(&lockfile),
            target_os: "any",
            target_arch: "any",
            platform: None,
            visiting: vec![],
            resolved: vec![],
        };
        let error = resolve_dependency_closure(&mut state, "foo".into(), None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("is not present in the lockfile"));
        Ok(())
    }

    #[test]
    fn rejects_malformed_release_event_candidates() -> Result<()> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let mut event = sign_release_event(&manifest, &"11".repeat(32), 1)?;
        assert!(release_event_is_v1(&event));
        event
            .tags
            .push(Tag::parse(vec!["x".into(), "00".repeat(32)])?);
        assert!(!release_event_is_v1(&event));
        Ok(())
    }

    #[test]
    fn creates_publisher_signed_revocation_event() -> Result<()> {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: Some("artifact-event-id".into()),
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let secret = "11".repeat(32);
        let release = sign_release_event(&manifest, &secret, 1_700_000_000)?;
        let revocation = sign_revocation_event(&release, &secret, "security issue", 1_700_000_001)?;
        assert_eq!(revocation.kind.as_u16(), 9901);
        let release_id = release.id.to_hex();
        assert_eq!(tag_value(&revocation, "e"), Some(release_id.as_str()));
        assert!(revocation.verify().is_ok());
        Ok(())
    }

    #[test]
    fn rejects_release_signed_by_the_wrong_publisher() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: keys.public_key().to_hex(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        assert!(sign_release_event(&manifest, &"22".repeat(32), 1_700_000_000).is_err());
        Ok(())
    }

    #[test]
    fn accepts_user_facing_npub_relay_identity() -> Result<()> {
        let keys = Keys::parse(&"11".repeat(32))?;
        let npub = keys.public_key().to_bech32()?;
        assert_eq!(PublicKey::parse(&npub)?, keys.public_key());
        assert_eq!(
            PublicKey::parse(&keys.public_key().to_hex())?,
            keys.public_key()
        );
        let publishers = configured_publishers(vec![npub.clone()], &Config::default())?;
        assert_eq!(publishers, vec![keys.public_key().to_hex()]);
        assert_eq!(
            normalize_publisher_reference(&npub),
            keys.public_key().to_hex()
        );
        assert_eq!(display_publisher(&keys.public_key().to_hex()), npub);
        Ok(())
    }

    #[test]
    fn refuses_install_without_dependencies() -> Result<()> {
        let dir = tempdir()?;
        let artifact = dir.path().join("app.bin");
        fs::write(&artifact, b"app")?;
        let manifest_path = dir.path().join("app.npack.json");
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "app".into(),
            version: "1.0.0".into(),
            artifact: "app.bin".into(),
            sha256: hash_file(&artifact)?,
            dependencies: vec![Dependency {
                publisher: None,
                name: "libfoo".into(),
                requirement: ">=2.0.0".into(),
            }],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: default_format(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        let error =
            install(&manifest, &manifest_path, Some(&dir.path().join("store"))).unwrap_err();
        assert!(error.to_string().contains("missing dependency libfoo"));
        Ok(())
    }

    #[test]
    fn refuses_install_with_conflicting_package() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        let artifact = dir.path().join("app.bin");
        fs::write(&artifact, b"app")?;
        fs::create_dir_all(&store)?;
        fs::write(
            store.join("installed.json"),
            serde_json::to_vec(&[InstalledPackage {
                publisher: "pub".into(),
                name: "old".into(),
                version: "1.2.0".into(),
                sha256: "00".repeat(32),
                artifact: store.join("old"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec![],
                provides: vec![],
            }])?,
        )?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "pub".into(),
            name: "new".into(),
            version: "1.0.0".into(),
            artifact: "app.bin".into(),
            sha256: hash_file(&artifact)?,
            dependencies: vec![],
            conflicts: vec![Dependency {
                publisher: Some("pub".into()),
                name: "old".into(),
                requirement: ">=1.0.0".into(),
            }],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "opaque".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        let manifest_path = dir.path().join("manifest.json");
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        let error = install(&manifest, &manifest_path, Some(&store)).unwrap_err();
        assert!(error.to_string().contains("conflicts with installed"));
        Ok(())
    }

    #[test]
    fn packs_and_extracts_npk_archive() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin/hello"), b"hello")?;
        let archive = dir.path().join("hello.npk");
        pack_npk(&source, &archive)?;
        let archive_again = dir.path().join("hello-again.npk");
        pack_npk(&source, &archive_again)?;
        assert_eq!(hash_file(&archive)?, hash_file(&archive_again)?);
        let destination = dir.path().join("extracted");
        let files = extract_npk(&archive, &destination)?;
        assert_eq!(files.len(), 2);
        assert_eq!(fs::read(destination.join("bin/hello"))?, b"hello");
        Ok(())
    }

    #[test]
    fn packs_and_extracts_npk_archive_with_long_paths() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        // Relative path over the 100-byte ustar name field: round-trips only
        // when pack_npk lets append_data emit GNU long-name extensions
        // instead of calling Header::set_path directly.
        let relative = "var/www/app/node_modules/@astrojs/sitemap/node_modules/zod/src/v3/benchmarks/fixtures/eslint.config.mjs";
        assert!(
            relative.len() > 100,
            "test path must overflow the name field"
        );
        let file = source.join(relative);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, b"long path contents")?;
        let archive = dir.path().join("long.npk");
        pack_npk(&source, &archive)?;
        let archive_again = dir.path().join("long-again.npk");
        pack_npk(&source, &archive_again)?;
        assert_eq!(hash_file(&archive)?, hash_file(&archive_again)?);
        let destination = dir.path().join("extracted");
        extract_npk(&archive, &destination)?;
        assert_eq!(fs::read(destination.join(relative))?, b"long path contents");
        Ok(())
    }

    #[test]
    fn extracts_npk_archive_with_npm_style_relative_symlinks() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("node_modules/.bin"))?;
        fs::create_dir_all(source.join("node_modules/acorn/bin"))?;
        fs::write(source.join("node_modules/acorn/bin/acorn"), b"#!node")?;
        symlink("../acorn/bin/acorn", source.join("node_modules/.bin/acorn"))?;
        let archive = dir.path().join("bin.npk");
        pack_npk(&source, &archive)?;
        let paths = npk_entry_paths(&archive)?;
        assert!(paths.contains(&PathBuf::from("node_modules/.bin/acorn")));
        let destination = dir.path().join("extracted");
        extract_npk(&archive, &destination)?;
        assert_eq!(
            fs::read_link(destination.join("node_modules/.bin/acorn"))?,
            PathBuf::from("../acorn/bin/acorn")
        );
        Ok(())
    }

    #[test]
    fn rejects_npk_archive_with_escaping_symlink_targets() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("var/www/app"))?;
        symlink("../../../../etc/passwd", source.join("var/www/app/escape"))?;
        let archive = dir.path().join("escape.npk");
        pack_npk(&source, &archive)?;
        let listing = npk_entry_paths(&archive);
        assert!(
            listing
                .as_ref()
                .is_err_and(|error| error.to_string().contains("unsafe symlink target")),
            "expected npk_entry_paths to reject the escaping target, got {listing:?}"
        );
        let extract = extract_npk(&archive, &dir.path().join("extracted"));
        assert!(
            extract
                .as_ref()
                .is_err_and(|error| error.to_string().contains("unsafe symlink target")),
            "expected extract_npk to reject the escaping target, got {extract:?}"
        );
        Ok(())
    }

    #[test]
    fn loads_embedded_manifest_from_npk() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join(".npack"))?;
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin/hello"), b"hello")?;
        let embedded = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: String::new(),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&embedded)?,
        )?;
        let archive = dir.path().join("hello.npk");
        pack_npk(&source, &archive)?;
        let manifest = load_embedded_manifest(&archive)?;
        assert_eq!(manifest.name, "hello");
        assert_eq!(manifest.sha256, hash_file(&archive)?);
        assert!(
            !npk_entry_paths(&archive)?
                .iter()
                .any(|path| path.starts_with(".npack"))
        );
        Ok(())
    }

    #[test]
    fn packs_npk_with_desktop_file_and_icon_metadata() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join(".npack"))?;
        fs::create_dir_all(source.join("bin"))?;
        fs::create_dir_all(source.join("share/icons"))?;
        fs::write(source.join("bin/hello"), b"hello")?;
        fs::write(source.join("share/icons/hello.png"), b"icon")?;
        fs::write(
            source.join("hello.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hello\nExec=hello\n",
        )?;
        let manifest = sample_manifest_with_app(AppMetadata {
            summary: Some("A friendly greeting".into()),
            description: Some("Prints a friendly greeting to the terminal.".into()),
            homepage: Some("https://example.com/hello".into()),
            license: Some("MIT".into()),
            categories: vec!["Utility".into()],
            icon: Some("share/icons/hello.png".into()),
            screenshots: vec!["https://example.com/hello/screenshot.png".into()],
            desktop_file: Some("hello.desktop".into()),
            release_date: Some("2026-01-15".into()),
            icon_blob: None,
            release_notes: None,
            support_url: None,
            download_size: None,
            installed_size: None,
            install_inputs: vec![],
        });
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let archive = dir.path().join("hello.npk");
        pack_npk(&source, &archive)?;
        let loaded = load_embedded_manifest(&archive)?;
        assert_eq!(loaded.app.summary.as_deref(), Some("A friendly greeting"));
        let xml = appstream_xml(&loaded);
        assert!(xml.contains("<summary>A friendly greeting</summary>"));
        assert!(xml.contains("<launchable type=\"desktop-id\">hello.desktop</launchable>"));
        assert!(xml.contains("type=\"desktop-application\""));
        assert!(xml.contains("<icon type=\"stock\">hello</icon>"));
        assert!(xml.contains("<release version=\"1.0.0\" date=\"2026-01-15\"/>"));
        assert!(xml.contains("<id>io.npack.npub1test.hello</id>"));
        Ok(())
    }

    #[test]
    fn console_application_appstream_advertises_its_binary() {
        let manifest = sample_manifest_with_app(AppMetadata::default());
        let xml = appstream_xml(&manifest);
        assert!(xml.contains("type=\"console-application\""));
        assert!(xml.contains("<provides>\n    <binary>hello</binary>\n  </provides>"));
        assert!(!xml.contains("<launchable"));
    }

    #[test]
    fn inspect_reports_the_package_icon() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join(".npack"))?;
        fs::create_dir_all(source.join("share/icons"))?;
        fs::write(source.join("share/icons/hello.png"), b"icon")?;
        let manifest = sample_manifest_with_app(AppMetadata {
            icon: Some("share/icons/hello.png".into()),
            ..AppMetadata::default()
        });
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let archive = dir.path().join("hello.npk");
        pack_npk(&source, &archive)?;
        let loaded = load_embedded_manifest(&archive)?;
        let report = inspect_npk(&loaded);
        assert!(report.contains("icon: share/icons/hello.png\n"));
        assert!(report.contains("dependencies: none\n"));
        Ok(())
    }

    #[test]
    fn inspect_omits_the_icon_line_when_the_package_declares_none() {
        let report = inspect_npk(&sample_manifest_with_app(AppMetadata::default()));
        assert!(!report.contains("icon:"));
    }

    #[test]
    fn rejects_manifest_referencing_a_missing_desktop_file() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join(".npack"))?;
        let manifest = sample_manifest_with_app(AppMetadata {
            desktop_file: Some("hello.desktop".into()),
            ..AppMetadata::default()
        });
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let archive = dir.path().join("hello.npk");
        let error = pack_npk(&source, &archive).unwrap_err();
        assert!(error.to_string().contains("desktop_file"));
        Ok(())
    }

    #[test]
    fn rejects_manifest_with_unsafe_app_icon_path() {
        let manifest = sample_manifest_with_app(AppMetadata {
            icon: Some("../escape.png".into()),
            ..AppMetadata::default()
        });
        let error = validate_manifest_metadata(&manifest, false).unwrap_err();
        assert!(error.to_string().contains("app.icon"));
    }

    #[test]
    fn rejects_manifest_with_malformed_release_date() {
        let manifest = sample_manifest_with_app(AppMetadata {
            release_date: Some("15-01-2026".into()),
            ..AppMetadata::default()
        });
        let error = validate_manifest_metadata(&manifest, false).unwrap_err();
        assert!(error.to_string().contains("release_date"));
    }

    #[test]
    fn validates_well_formed_application_desktop_files() {
        validate_desktop_file("[Desktop Entry]\nType=Application\nName=Hello\nExec=hello\n")
            .expect("valid desktop entry should be accepted");
    }

    #[test]
    fn rejects_application_desktop_files_missing_exec() {
        let error =
            validate_desktop_file("[Desktop Entry]\nType=Application\nName=Hello\n").unwrap_err();
        assert!(error.to_string().contains("Exec"));
    }

    #[test]
    fn rejects_desktop_files_without_a_desktop_entry_group() {
        let error =
            validate_desktop_file("Type=Application\nName=Hello\nExec=hello\n").unwrap_err();
        assert!(error.to_string().contains("[Desktop Entry]"));
    }

    fn sample_manifest_with_app(app: AppMetadata) -> Manifest {
        Manifest {
            app,
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "hello.npk".into(),
            sha256: String::new(),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        }
    }

    #[test]
    fn rejects_unsafe_embedded_manifest_artifact() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("source");
        fs::create_dir_all(source.join(".npack"))?;
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "npub1test".into(),
            name: "hello".into(),
            version: "1.0.0".into(),
            artifact: "../hello.npk".into(),
            sha256: String::new(),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: "npk".into(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let error = pack_npk(&source, &dir.path().join("hello.npk")).unwrap_err();
        assert!(error.to_string().contains("safe filename"));
        Ok(())
    }

    #[test]
    fn refuses_removing_required_dependency() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        fs::create_dir_all(&store)?;
        let installed = vec![
            InstalledPackage {
                publisher: "pub".into(),
                name: "libfoo".into(),
                version: "2.0.0".into(),
                sha256: "00".repeat(32),
                artifact: store.join("libfoo"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec![],
                provides: vec!["libfoo.so.2".into()],
            },
            InstalledPackage {
                publisher: "app-pub".into(),
                name: "app".into(),
                version: "1.0.0".into(),
                sha256: "11".repeat(32),
                artifact: store.join("app"),
                format: default_format(),
                app_id: None,
                dependencies: vec![Dependency {
                    publisher: Some("pub".into()),
                    name: "libfoo".into(),
                    requirement: ">=2.0.0".into(),
                }],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec![],
                provides: vec![],
            },
        ];
        fs::write(
            store.join("installed.json"),
            serde_json::to_vec(&installed)?,
        )?;
        let error = remove_package("pub/libfoo", Some(&store)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("required by an installed package")
        );
        Ok(())
    }

    #[test]
    fn refuses_removing_required_runtime_provider() -> Result<()> {
        let dir = tempdir()?;
        let store = dir.path().join("store");
        fs::create_dir_all(&store)?;
        let packages = vec![
            InstalledPackage {
                publisher: "pub".into(),
                name: "libfoo".into(),
                version: "2.0.0".into(),
                sha256: "00".repeat(32),
                artifact: store.join("libfoo"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec![],
                provides: vec!["libfoo.so.2".into()],
            },
            InstalledPackage {
                publisher: "app-pub".into(),
                name: "app".into(),
                version: "1.0.0".into(),
                sha256: "11".repeat(32),
                artifact: store.join("app"),
                format: default_format(),
                app_id: None,
                dependencies: vec![],
                conflicts: vec![],
                files: vec![],
                runtime_requires: vec!["libfoo.so.2".into()],
                provides: vec![],
            },
        ];
        fs::write(store.join("installed.json"), serde_json::to_vec(&packages)?)?;
        let error = remove_package("pub/libfoo", Some(&store)).unwrap_err();
        assert!(error.to_string().contains("runtime capability"));
        Ok(())
    }

    #[test]
    fn matches_versioned_capabilities() {
        assert!(capability_satisfies(
            "libfoo-api >=2.0.0",
            "libfoo-api@2.4.1"
        ));
        assert!(!capability_satisfies(
            "libfoo-api >=3.0.0",
            "libfoo-api@2.4.1"
        ));
        assert!(capability_satisfies("libfoo.so.2", "libfoo.so.2"));
    }

    #[test]
    fn matches_publisher_qualified_package_requirements() {
        let manifest = Manifest {
            app: AppMetadata::default(),
            publisher: "pub".into(),
            name: "libfoo".into(),
            version: "2.4.1".into(),
            artifact: "libfoo.npk".into(),
            sha256: "00".repeat(32),
            dependencies: vec![],
            conflicts: vec![],
            artifact_event: None,
            repo: None,
            commit: None,
            os: default_os(),
            arch: default_arch(),
            format: default_format(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            runtime_requires: vec![],
            provides: vec![],
            post_install: vec![],
        };
        assert!(manifest_satisfies_dependency(
            &manifest,
            &Dependency {
                publisher: Some("pub".into()),
                name: "libfoo".into(),
                requirement: ">=2.0.0".into(),
            }
        ));
        assert!(!manifest_satisfies_dependency(
            &manifest,
            &Dependency {
                publisher: Some("other".into()),
                name: "libfoo".into(),
                requirement: ">=2.0.0".into(),
            }
        ));
    }

    #[test]
    fn includes_host_multiarch_library_paths() {
        let directories = host_library_directories();
        assert!(
            directories
                .iter()
                .any(|directory| directory == Path::new("/lib"))
        );
        if ARCH == "x86_64" {
            assert!(
                directories
                    .iter()
                    .any(|directory| directory == Path::new("/lib/x86_64-linux-gnu"))
            );
        }
    }

    #[test]
    fn post_install_capabilities_follow_the_actions() {
        let capabilities = post_install_capabilities(
            [
                "run-script share/tool/post-install.sh",
                "register-service lib/systemd/user/tool.service",
                "create-directory var/cache",
            ]
            .into_iter(),
        );
        assert_eq!(capabilities, ["post-install-script", "service-manager"]);
        assert!(post_install_capabilities(["create-directory var/cache"].into_iter()).is_empty());
    }

    #[test]
    fn post_install_actions_are_scoped() -> Result<()> {
        let dir = tempdir()?;
        run_post_install(
            &[PostInstallAction {
                action: "create-directory".into(),
                path: "var/cache".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )?;
        assert!(dir.path().join("var/cache").is_dir());
        let error = run_post_install(
            &[PostInstallAction {
                action: "create-directory".into(),
                path: "../escape".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("unsafe post-install path"));
        let error = run_post_install(
            &[PostInstallAction {
                action: "register-service".into(),
                path: "hello.service".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("service-manager"));
        Ok(())
    }

    #[test]
    fn rolls_back_post_install_service_and_directories() -> Result<()> {
        let dir = tempdir()?;
        let service = dir.path().join("example.service");
        fs::write(&service, b"new service")?;
        let permissions = fs::metadata(&service)?.permissions();
        let created_directory = dir.path().join("created");
        fs::create_dir(&created_directory)?;

        rollback_post_install(
            std::slice::from_ref(&service),
            std::slice::from_ref(&created_directory),
            &[(
                service.clone(),
                Some((b"old service".to_vec(), permissions)),
            )],
        )?;

        assert_eq!(fs::read(&service)?, b"old service");
        assert!(!created_directory.exists());
        Ok(())
    }

    fn tool_available(program: &str) -> bool {
        std::process::Command::new(program)
            .arg("--version")
            .output()
            .is_ok()
    }

    #[test]
    fn post_install_cache_actions_are_scoped() -> Result<()> {
        let dir = tempdir()?;
        for path in ["../escape", ""] {
            let error = run_post_install(
                &[PostInstallAction {
                    action: "compile-schemas".into(),
                    path: path.into(),
                }],
                dir.path(),
                true,
                &[],
                "test/publisher",
                "test",
                "1.0.0",
            )
            .unwrap_err();
            assert!(error.to_string().contains("unsafe post-install path"));
        }
        let error = run_post_install(
            &[PostInstallAction {
                action: "run-anything".into(),
                path: "share".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported post-install action")
        );
        Ok(())
    }

    #[test]
    fn post_install_scripts_require_capability_and_user_scope() -> Result<()> {
        let dir = tempdir()?;
        let prefix = dir.path().join("prefix");
        let script = prefix.join("share/npack-test/hello.sh");
        fs::create_dir_all(script.parent().unwrap())?;
        fs::write(
            &script,
            "#!/bin/sh\nprintf '%s:%s' \"$NPACK_PACKAGE_NAME\" \"$NPACK_VERSION\" > \"$NPACK_PREFIX/ran\"\n",
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let action = PostInstallAction {
            action: "run-script".into(),
            path: "share/npack-test/hello.sh".into(),
        };
        let canonical_prefix = prefix.canonicalize()?;

        let error = run_post_install(
            std::slice::from_ref(&action),
            &prefix,
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("post-install-script"));

        let error = run_post_install(
            std::slice::from_ref(&action),
            &prefix,
            false,
            &["post-install-script".into()],
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("user install"));

        run_post_install(
            std::slice::from_ref(&action),
            &prefix,
            true,
            &["post-install-script".into()],
            "test/publisher",
            "test",
            "1.0.0",
        )?;
        assert_eq!(fs::read(canonical_prefix.join("ran"))?, b"test:1.0.0");
        Ok(())
    }

    #[test]
    fn post_install_script_paths_and_modes_are_checked() -> Result<()> {
        let dir = tempdir()?;
        let prefix = dir.path().join("prefix");
        let script = prefix.join("share/npack-test/hello.sh");
        fs::create_dir_all(script.parent().unwrap())?;
        fs::write(&script, "#!/bin/sh\nexit 0\n")?;
        let capabilities = ["post-install-script".to_string()];

        let error = run_post_install(
            &[PostInstallAction {
                action: "run-script".into(),
                path: "../hello.sh".into(),
            }],
            &prefix,
            true,
            &capabilities,
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("unsafe post-install path"));

        fs::set_permissions(&script, fs::Permissions::from_mode(0o644))?;
        let error = run_post_install(
            &[PostInstallAction {
                action: "run-script".into(),
                path: "share/npack-test/hello.sh".into(),
            }],
            &prefix,
            true,
            &capabilities,
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("not executable"));

        // A symlink inside the prefix must not let the script escape it.
        let outside = dir.path().join("outside.sh");
        fs::write(&outside, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755))?;
        fs::remove_file(&script)?;
        std::os::unix::fs::symlink(&outside, &script)?;
        let error = run_post_install(
            &[PostInstallAction {
                action: "run-script".into(),
                path: "share/npack-test/hello.sh".into(),
            }],
            &prefix,
            true,
            &capabilities,
            "test/publisher",
            "test",
            "1.0.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("escapes the install prefix"));
        Ok(())
    }

    #[test]
    fn post_install_cache_actions_run_their_tools() -> Result<()> {
        if !tool_available("glib-compile-schemas") || !tool_available("update-mime-database") {
            return Ok(());
        }
        let dir = tempdir()?;
        let schemas = dir.path().join("share/glib-2.0/schemas");
        fs::create_dir_all(&schemas)?;
        fs::write(
            schemas.join("io.npack.Test.gschema.xml"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<schemalist>
  <schema id="io.npack.Test" path="/io/npack/Test/">
    <key name="enabled" type="b">
      <default>true</default>
    </key>
  </schema>
</schemalist>
"#,
        )?;
        let files = run_post_install(
            &[PostInstallAction {
                action: "compile-schemas".into(),
                path: "share/glib-2.0/schemas".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )?;
        // The compiled cache is shared, so it is not a package-owned file.
        assert!(files.is_empty());
        assert!(schemas.join("gschemas.compiled").is_file());

        let mime = dir.path().join("share/mime");
        fs::create_dir_all(mime.join("packages"))?;
        fs::write(
            mime.join("packages/io.npack.Test.xml"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-npack-test">
    <comment>npack test</comment>
    <glob pattern="*.npktest"/>
  </mime-type>
</mime-info>
"#,
        )?;
        let files = run_post_install(
            &[PostInstallAction {
                action: "update-mime-database".into(),
                path: "share/mime".into(),
            }],
            dir.path(),
            true,
            &[],
            "test/publisher",
            "test",
            "1.0.0",
        )?;
        assert!(files.is_empty());
        assert!(mime.join("mime.cache").is_file());
        Ok(())
    }

    #[test]
    fn rollback_removes_a_cache_that_did_not_exist() -> Result<()> {
        let dir = tempdir()?;
        let cache = dir.path().join("gschemas.compiled");
        fs::write(&cache, b"partial")?;
        rollback_post_install(&[], &[], &[(cache.clone(), None)])?;
        assert!(!cache.exists());
        Ok(())
    }

    #[test]
    fn lockfile_validates_dependency_graph_and_conflicts() -> Result<()> {
        let publisher = "11".repeat(32);
        let lockfile = Lockfile {
            version: 1,
            packages: vec![
                LockedPackage {
                    publisher: publisher.clone(),
                    name: "libfoo".into(),
                    version: "2.1.0".into(),
                    sha256: "aa".repeat(32),
                    dependencies: vec![],
                    conflicts: vec![],
                    runtime_requires: vec![],
                    provides: vec![],
                },
                LockedPackage {
                    publisher: "22".repeat(32),
                    name: "app".into(),
                    version: "1.0.0".into(),
                    sha256: "bb".repeat(32),
                    dependencies: vec![Dependency {
                        publisher: Some(publisher.clone()),
                        name: "libfoo".into(),
                        requirement: ">=2.0.0".into(),
                    }],
                    conflicts: vec![],
                    runtime_requires: vec!["libc.so.6".into()],
                    provides: vec![],
                },
            ],
        };
        validate_lockfile_graph(&lockfile)?;

        let mut invalid = lockfile.clone();
        invalid.packages[1].dependencies[0].requirement = ">=3.0.0".into();
        assert!(validate_lockfile_graph(&invalid).is_err());

        let mut capabilities = lockfile.clone();
        capabilities.packages[1]
            .runtime_requires
            .push("libssl.so.3".into());
        let installed = vec![
            format!("{}/{}", publisher, "libfoo"),
            format!("{}/{}", "22".repeat(32), "app"),
        ];
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("packages"))?;
        fs::write(
            root.path().join("installed.json"),
            serde_json::to_vec(&[
                InstalledPackage {
                    publisher: publisher.clone(),
                    name: "libfoo".into(),
                    version: "2.1.0".into(),
                    sha256: "aa".repeat(32),
                    artifact: root.path().join("libfoo"),
                    format: default_format(),
                    app_id: None,
                    dependencies: vec![],
                    conflicts: vec![],
                    files: vec![],
                    runtime_requires: vec![],
                    provides: vec![],
                },
                InstalledPackage {
                    publisher: "22".repeat(32),
                    name: "app".into(),
                    version: "1.0.0".into(),
                    sha256: "bb".repeat(32),
                    artifact: root.path().join("app"),
                    format: default_format(),
                    app_id: None,
                    dependencies: lockfile.packages[1].dependencies.clone(),
                    conflicts: vec![],
                    files: vec![],
                    runtime_requires: vec![],
                    provides: vec![],
                },
            ])?,
        )?;
        verify_locked_order(&lockfile, &installed)?;
        assert!(verify_locked_install(&capabilities, root.path()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn daemon_serves_list_installed_and_rejects_unknown_methods() -> Result<()> {
        let dir = tempdir()?;
        let socket_path = dir.path().join("npackd.sock");
        let store = dir.path().join("store");
        fs::create_dir_all(&store)?;

        let listener = tokio::net::UnixListener::bind(&socket_path)?;
        let state = Arc::new(DaemonState::new(Config::default(), DaemonRole::User));
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            handle_daemon_connection(stream, &state, None)
                .await
                .unwrap();
        };

        let client_work = async {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let mut client = tokio::net::UnixStream::connect(&socket_path).await?;
            let request = serde_json::json!({
                "id": 1,
                "method": "ListInstalled",
                "params": { "store": store },
            });
            client
                .write_all(format!("{}\n", request).as_bytes())
                .await?;
            client
                .write_all(b"{\"id\":2,\"method\":\"NoSuchMethod\"}\n")
                .await?;
            drop(client.shutdown().await);

            let (read_half, _write_half) = client.into_split();
            let mut lines = BufReader::new(read_half).lines();

            let first = lines.next_line().await?.context("expected first reply")?;
            let first: serde_json::Value = serde_json::from_str(&first)?;
            assert_eq!(first["id"], 1);
            assert_eq!(first["result"], serde_json::json!([]));

            let second = lines.next_line().await?.context("expected second reply")?;
            let second: serde_json::Value = serde_json::from_str(&second)?;
            assert_eq!(second["id"], 2);
            assert!(second["error"].as_str().unwrap().contains("unknown method"));
            Ok::<(), anyhow::Error>(())
        };

        let ((), result) = tokio::join!(server, client_work);
        result?;
        Ok(())
    }

    #[test]
    fn required_authorization_gates_only_the_system_daemons_mutating_methods() {
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "Install"),
            Some("io.npack.install")
        );
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "Remove"),
            Some("io.npack.remove")
        );
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "Update"),
            Some("io.npack.update")
        );
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "Rollback"),
            Some("io.npack.update"),
            "switching versions changes installed software"
        );
        for method in ["GetHistory", "ListRollbacks"] {
            assert_eq!(
                required_authorization(DaemonRole::System, 1000, method),
                None
            );
        }
        for method in [
            "AddTrustedPublisher",
            "RemoveTrustedPublisher",
            "SaveConfig",
        ] {
            assert_eq!(
                required_authorization(DaemonRole::System, 1000, method),
                Some("io.npack.configure"),
                "{method} changes what root will install, so it is gated"
            );
        }
        for method in ["GetConfig", "ListTrustedPublishers"] {
            assert_eq!(
                required_authorization(DaemonRole::System, 1000, method),
                None
            );
        }
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "ListInstalled"),
            None
        );
        assert_eq!(
            required_authorization(DaemonRole::System, 0, "Install"),
            None,
            "root peers of the system daemon are already fully privileged"
        );
        assert_eq!(
            required_authorization(DaemonRole::User, 1000, "Install"),
            None,
            "the user daemon never gates its own owner's requests"
        );
    }

    #[test]
    fn current_uid_matches_the_running_processs_own_uid() {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .unwrap();
        let expected: u32 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(current_uid(), Some(expected));
    }

    #[tokio::test]
    async fn system_daemon_denies_install_from_an_unauthorized_non_root_peer() -> Result<()> {
        // Exercises the real `pkcheck` binary (no mock authority): with no
        // `io.npack.install` action registered on the test machine's
        // polkit, a non-root peer must be denied before the request ever
        // reaches package resolution.
        if std::process::Command::new("pkcheck")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: pkcheck is not installed");
            return Ok(());
        }
        if current_uid() == Some(0) {
            eprintln!("skipping: running as root, which the system daemon never gates");
            return Ok(());
        }

        let dir = tempdir()?;
        let socket_path = dir.path().join("npackd-system.sock");
        let listener = tokio::net::UnixListener::bind(&socket_path)?;
        let state = Arc::new(DaemonState::new(Config::default(), DaemonRole::System));

        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let peer = stream.peer_cred().ok();
            handle_daemon_connection(stream, &state, peer)
                .await
                .unwrap();
        };

        let client_work = async {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let mut client = tokio::net::UnixStream::connect(&socket_path).await?;
            let request = serde_json::json!({
                "id": 1,
                "method": "Install",
                "params": { "package": "pub/pkg", "relay": [] },
            });
            client
                .write_all(format!("{}\n", request).as_bytes())
                .await?;
            drop(client.shutdown().await);

            let (read_half, _write_half) = client.into_split();
            let mut lines = BufReader::new(read_half).lines();
            let reply = lines.next_line().await?.context("expected a reply")?;
            let reply: serde_json::Value = serde_json::from_str(&reply)?;
            assert!(
                reply["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("not authorized")),
                "expected a not-authorized error, got {reply}"
            );
            Ok::<(), anyhow::Error>(())
        };

        let ((), result) = tokio::join!(server, client_work);
        result?;
        Ok(())
    }

    #[tokio::test]
    async fn daemon_serves_concurrent_connections() -> Result<()> {
        let dir = tempdir()?;
        let socket_path = dir.path().join("npackd.sock");
        let store = dir.path().join("store");
        fs::create_dir_all(&store)?;

        let daemon = tokio::spawn(run_daemon(
            Some(socket_path.clone()),
            Config::default(),
            DaemonRole::User,
            false,
            0,
        ));
        // run_daemon loops forever binding the socket at startup; poll until
        // the socket file exists rather than sleeping a fixed guess.
        for _ in 0..100 {
            if socket_path.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        async fn list_installed(socket_path: &Path, store: &Path) -> Result<serde_json::Value> {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let mut client = tokio::net::UnixStream::connect(socket_path).await?;
            let request = serde_json::json!({
                "id": 1,
                "method": "ListInstalled",
                "params": { "store": store },
            });
            client
                .write_all(format!("{}\n", request).as_bytes())
                .await?;
            let (read_half, _write_half) = client.into_split();
            let mut lines = BufReader::new(read_half).lines();
            let line = lines.next_line().await?.context("expected a reply")?;
            Ok(serde_json::from_str(&line)?)
        }

        let (first, second) = tokio::join!(
            list_installed(&socket_path, &store),
            list_installed(&socket_path, &store)
        );
        assert_eq!(first?["result"], serde_json::json!([]));
        assert_eq!(second?["result"], serde_json::json!([]));

        daemon.abort();
        Ok(())
    }

    #[tokio::test]
    async fn install_remote_package_respects_cancellation_before_starting_a_package() -> Result<()>
    {
        let dir = tempdir()?;
        let root = dir.path().join("root");
        let prefix = dir.path().join("prefix");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&prefix)?;
        let client = Client::default();
        let mut state = ResolverState {
            client: &client,
            allowed_capabilities: &[],
            allow_post_install_from_trusted: false,
            user: false,
            trusted_publishers: &[],
            blossom_servers: &[],
            root: &root,
            prefix: &prefix,
            locked_packages: None,
            platform: None,
            visiting: Vec::new(),
            installed: Vec::new(),
            selected: HashMap::new(),
            offline: false,
            control: Some({
                let control = TransactionControl::new();
                control.request_cancel();
                control
            }),
        };
        let error = install_remote_package(&mut state, "hello".into(), None, None)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "installation cancelled");
        assert!(state.installed.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn transactions_report_running_then_succeeded_and_reject_unknown_ids() -> Result<()> {
        let state = Arc::new(DaemonState::new(Config::default(), DaemonRole::User));
        let id = state.start_transaction(|_cancel| async { Ok(serde_json::json!({"ok": true})) });

        let running = daemon_get_transaction(&state, serde_json::json!({ "transaction_id": id }))?;
        assert_eq!(running["status"], "running");

        let mut final_status = None;
        for _ in 0..200 {
            let status =
                daemon_get_transaction(&state, serde_json::json!({ "transaction_id": id }))?;
            if status["status"] != "running" {
                final_status = Some(status);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let final_status = final_status.context("transaction never left the running state")?;
        assert_eq!(final_status["status"], "succeeded");
        assert_eq!(final_status["result"], serde_json::json!({"ok": true}));

        assert!(
            daemon_get_transaction(&state, serde_json::json!({ "transaction_id": 999_999 }))
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn cancel_transaction_stops_a_cooperative_task() -> Result<()> {
        let state = Arc::new(DaemonState::new(Config::default(), DaemonRole::User));
        let id = state.start_transaction(|control| async move {
            loop {
                if control.is_cancelled() {
                    bail!("update cancelled");
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });

        daemon_cancel_transaction(&state, serde_json::json!({ "transaction_id": id }))?;

        for _ in 0..200 {
            let status =
                daemon_get_transaction(&state, serde_json::json!({ "transaction_id": id }))?;
            if status["status"] != "running" {
                assert_eq!(status["status"], "cancelled");
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("transaction never reported cancelled");
    }

    #[tokio::test]
    async fn get_transaction_reports_progress_while_running() -> Result<()> {
        let state = Arc::new(DaemonState::new(Config::default(), DaemonRole::User));
        let id = state.start_transaction(|control| async move {
            control.set_progress("resolving", Some("npub1.../myapp"), None);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            Ok(serde_json::json!({"done": true}))
        });

        let mut saw_progress = false;
        for _ in 0..200 {
            let status =
                daemon_get_transaction(&state, serde_json::json!({ "transaction_id": id }))?;
            if status["status"] == "running" {
                if status["progress"]["stage"] == "resolving" {
                    assert_eq!(status["progress"]["package"], "npub1.../myapp");
                    saw_progress = true;
                    break;
                }
            } else {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert!(saw_progress, "never observed the resolving progress stage");

        for _ in 0..200 {
            let status =
                daemon_get_transaction(&state, serde_json::json!({ "transaction_id": id }))?;
            if status["status"] != "running" {
                assert_eq!(status["status"], "succeeded");
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("transaction never completed");
    }

    const TEST_PUBKEY_HEX: &str =
        "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

    fn call_daemon(
        state: &Arc<DaemonState>,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(dispatch_daemon_request(
            state,
            DaemonRequest {
                id: 1,
                method: method.to_owned(),
                params,
            },
            None,
        ))
    }

    fn state_with_config_file(dir: &Path) -> (Arc<DaemonState>, PathBuf) {
        let path = dir.join("npack/config.toml");
        let config = load_config_from(Some(&path)).unwrap();
        let state = Arc::new(DaemonState::with_config_path(
            config,
            DaemonRole::User,
            Some(path.clone()),
        ));
        (state, path)
    }

    #[test]
    fn missing_config_means_first_run_with_builtin_defaults() -> Result<()> {
        let dir = tempdir()?;
        let config = load_config_from(Some(&dir.path().join("config.toml")))?;
        assert!(config.first_run);
        assert!(config.relays_defaulted && config.blossom_defaulted);
        assert!(!config.network.relays.is_empty());
        assert!(!config.storage.blossom.is_empty());
        assert!(
            config.trust.publishers.is_empty(),
            "no publisher is pre-trusted"
        );
        // The defaults must satisfy the CLI's non-empty requirements.
        assert!(configured_relays(Vec::new(), &config).is_ok());
        assert!(configured_servers(Vec::new(), &config).is_ok());
        Ok(())
    }

    #[test]
    fn user_configured_endpoints_win_over_defaults() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[network]\nrelays = [\"ws://127.0.0.1:1\"]\n[storage]\nblossom = [\"http://127.0.0.1:2\"]\n",
        )?;
        let config = load_config_from(Some(&path))?;
        assert!(!config.first_run && !config.relays_defaulted && !config.blossom_defaulted);
        assert_eq!(config.network.relays, ["ws://127.0.0.1:1"]);
        assert_eq!(config.storage.blossom, ["http://127.0.0.1:2"]);
        Ok(())
    }

    #[test]
    fn trusted_publishers_round_trip_through_the_daemon_and_config_file() -> Result<()> {
        let dir = tempdir()?;
        let (state, path) = state_with_config_file(dir.path());
        assert_eq!(
            call_daemon(&state, "GetConfig", serde_json::json!({}))?["first_run"],
            true
        );

        let added = call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": TEST_PUBKEY_HEX }),
        )?;
        assert_eq!(added["publisher"], TEST_PUBKEY_HEX);
        assert!(added["npub"].as_str().unwrap().starts_with("npub1"));
        // Adding twice does not duplicate.
        call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": added["npub"] }),
        )?;
        let listed = call_daemon(&state, "ListTrustedPublishers", serde_json::json!({}))?;
        assert_eq!(listed.as_array().unwrap().len(), 1);

        // Persisted, and a fresh load sees it and is no longer a first run.
        let reloaded = load_config_from(Some(&path))?;
        assert!(!reloaded.first_run);
        assert_eq!(
            configured_publishers(Vec::new(), &reloaded)?,
            [TEST_PUBKEY_HEX]
        );
        assert_eq!(trust_status(&state.config(), TEST_PUBKEY_HEX), "trusted");

        let removed = call_daemon(
            &state,
            "RemoveTrustedPublisher",
            serde_json::json!({ "publisher": added["npub"] }),
        )?;
        assert_eq!(removed["removed"], true);
        assert_eq!(trust_status(&state.config(), TEST_PUBKEY_HEX), "unknown");
        assert!(load_config_from(Some(&path))?.trust.publishers.is_empty());
        Ok(())
    }

    #[test]
    fn editing_trust_keeps_unrelated_config_keys_and_rejects_bad_keys() -> Result<()> {
        let dir = tempdir()?;
        let (state, path) = state_with_config_file(dir.path());
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(
            &path,
            "[install]\nuser = true\n[identity]\npubkey = \"abc\"\n",
        )?;
        call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": TEST_PUBKEY_HEX }),
        )?;
        let reloaded = load_config_from(Some(&path))?;
        assert!(reloaded.install.user);
        assert_eq!(reloaded.identity.pubkey.as_deref(), Some("abc"));

        let error = call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": "not-a-key" }),
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid publisher key"));

        // A config file that does not parse is never overwritten.
        fs::write(&path, "this is = not [valid")?;
        // A key that is not yet trusted forces a write attempt.
        assert!(
            call_daemon(
                &state,
                "AddTrustedPublisher",
                serde_json::json!({ "publisher": "ee".repeat(32) }),
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, "this is = not [valid");
        Ok(())
    }

    #[test]
    fn save_config_persists_validates_and_ends_first_run() -> Result<()> {
        let dir = tempdir()?;
        let (state, path) = state_with_config_file(dir.path());
        let saved = call_daemon(&state, "SaveConfig", serde_json::json!({}))?;
        assert_eq!(saved["first_run"], false);
        let reloaded = load_config_from(Some(&path))?;
        assert!(!reloaded.first_run && !reloaded.relays_defaulted);
        assert_eq!(reloaded.network.relays, DEFAULT_RELAYS);

        let saved = call_daemon(
            &state,
            "SaveConfig",
            serde_json::json!({ "relays": [" wss://relay.example/ ", "wss://relay.example"] }),
        )?;
        assert_eq!(saved["relays"], serde_json::json!(["wss://relay.example"]));

        let saved = call_daemon(
            &state,
            "SaveConfig",
            serde_json::json!({ "allow_post_install_from_trusted": true }),
        )?;
        assert_eq!(saved["allow_post_install_from_trusted"], true);
        let reloaded = load_config_from(Some(&path))?;
        assert!(reloaded.install.allow_post_install_from_trusted);
        assert!(fs::read_to_string(&path)?.contains("allow_post_install_from_trusted"));

        let saved = call_daemon(
            &state,
            "SaveConfig",
            serde_json::json!({ "allow_post_install_from_trusted": false }),
        )?;
        assert_eq!(saved["allow_post_install_from_trusted"], false);
        assert!(
            !load_config_from(Some(&path))?
                .install
                .allow_post_install_from_trusted
        );

        let error = call_daemon(
            &state,
            "SaveConfig",
            serde_json::json!({ "relays": ["https://not-a-relay"] }),
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid relay"));
        Ok(())
    }

    #[test]
    fn post_install_auto_grant_needs_the_preference_trust_and_a_script() {
        let publisher = "11".repeat(32);
        let actions = |name: &str| {
            vec![PostInstallAction {
                action: name.into(),
                path: PathBuf::from("share/tool/post-install.sh"),
            }]
        };
        let trusted = std::slice::from_ref(&publisher);
        assert!(auto_grants_post_install_script(
            true,
            trusted,
            &publisher,
            &actions("run-script")
        ));
        assert!(!auto_grants_post_install_script(
            false,
            trusted,
            &publisher,
            &actions("run-script")
        ));
        assert!(!auto_grants_post_install_script(
            true,
            &[],
            &publisher,
            &actions("run-script")
        ));
        assert!(!auto_grants_post_install_script(
            true,
            std::slice::from_ref(&publisher),
            &publisher,
            &actions("register-service")
        ));
        assert!(!auto_grants_post_install_script(
            true,
            std::slice::from_ref(&publisher),
            &"22".repeat(32),
            &actions("run-script")
        ));
    }

    #[test]
    fn daemon_errors_carry_a_stable_code() {
        for (message, code) in [
            ("unknown method Bogus", "unknown_method"),
            ("invalid Search params: missing field", "invalid_params"),
            (
                "not authorized for io.npack.install: denied",
                "not_authorized",
            ),
            ("no relays configured; pass --relay", "no_relays"),
            (
                "timed out connecting to configured Nostr relays",
                "relay_unreachable",
            ),
            (
                "another npack operation is already in progress (pid 4)",
                "store_busy",
            ),
            (
                "publisher is not in the trusted publisher list",
                "publisher_untrusted",
            ),
            ("no verified release found for hello", "not_found"),
            ("installation cancelled", "cancelled"),
            ("invalid publisher key: junk", "invalid_input"),
            ("invalid relay https://x: expected a URL", "invalid_input"),
            ("something unexpected", "internal"),
        ] {
            assert_eq!(daemon_error_code(message), code, "{message}");
        }
        let response = DaemonResponse::err(7, "unknown method Bogus");
        assert_eq!(
            serde_json::to_value(&response).unwrap()["error_code"],
            "unknown_method"
        );
        let ok = serde_json::to_value(DaemonResponse::ok(7, serde_json::json!(1))).unwrap();
        assert!(
            ok.get("error_code").is_none(),
            "success responses are unchanged"
        );
    }

    #[test]
    fn parses_nip05_identifiers_and_rejects_non_public_ones() {
        let alice = parse_nip05(" Alice@Example.COM ").unwrap();
        assert_eq!(
            (alice.name.as_str(), alice.domain.as_str()),
            ("alice", "example.com")
        );
        assert_eq!(alice.display(), "alice@example.com");
        let root = parse_nip05("example.com").unwrap();
        assert_eq!(root.name, "_");
        assert_eq!(root.display(), "example.com");
        for bad in [
            "",
            "alice@",
            "@example.com",
            "alice@localhost",
            "alice@127.0.0.1",
            "alice@[::1]",
            "alice@example.com:8080",
            "alice@printer.local",
            "alice@intranet.internal",
            "alice@-bad.example.com",
            "ali ce@example.com",
            "alice@exa mple.com",
            "npub10xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqpkge6d",
            TEST_PUBKEY_HEX,
        ] {
            assert!(parse_nip05(bad).is_none(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn profile_text_from_strangers_is_sanitised() {
        assert_eq!(
            sanitize_display_text("  Alice\u{202e}evil  ").as_deref(),
            Some("Aliceevil")
        );
        assert_eq!(sanitize_display_text("a\nb\u{0}c").as_deref(), Some("abc"));
        assert_eq!(sanitize_display_text("   "), None);
        assert_eq!(sanitize_display_text(&"x".repeat(200)).unwrap().len(), 64);
    }

    /// Serves one canned HTTP response on a loopback port and returns its base URL.
    async fn serve_http_once(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer).await;
                let _ = stream.write_all(&response).await;
            }
        });
        format!("http://{address}")
    }

    fn http_ok(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn nip05_lookup_returns_the_mapped_key() -> Result<()> {
        let id = parse_nip05("alice@example.com").unwrap();
        let base = serve_http_once(http_ok(&format!(
            r#"{{"names":{{"alice":"{}"}}}}"#,
            TEST_PUBKEY_HEX.to_uppercase()
        )))
        .await;
        assert_eq!(
            fetch_nip05_pubkey_at(&base, &id, false).await?,
            TEST_PUBKEY_HEX
        );
        Ok(())
    }

    #[tokio::test]
    async fn nip05_lookup_rejects_bad_answers() {
        let id = parse_nip05("alice@example.com").unwrap();
        let missing = serve_http_once(http_ok(r#"{"names":{"bob":"00"}}"#)).await;
        assert!(fetch_nip05_pubkey_at(&missing, &id, false).await.is_err());

        let not_hex = serve_http_once(http_ok(
            r#"{"names":{"alice":"npub10xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqpkge6d"}}"#,
        ))
        .await;
        assert!(fetch_nip05_pubkey_at(&not_hex, &id, false).await.is_err());

        let garbage = serve_http_once(http_ok("not json")).await;
        assert!(fetch_nip05_pubkey_at(&garbage, &id, false).await.is_err());

        let redirect = serve_http_once(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )
        .await;
        let error = fetch_nip05_pubkey_at(&redirect, &id, false)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("302"),
            "redirects are not followed: {error}"
        );

        let huge = serve_http_once(http_ok(&" ".repeat(NIP05_MAX_BYTES + 10))).await;
        let error = fetch_nip05_pubkey_at(&huge, &id, false).await.unwrap_err();
        assert!(error.to_string().contains("larger than"));

        // Production refuses plain http outright.
        let plain = serve_http_once(http_ok(r#"{"names":{}}"#)).await;
        assert!(fetch_nip05_pubkey_at(&plain, &id, true).await.is_err());
    }

    #[tokio::test]
    async fn publisher_input_accepts_keys_and_rejects_junk_without_network() -> Result<()> {
        let (hex, name) = resolve_publisher_input(TEST_PUBKEY_HEX).await?;
        assert_eq!(hex, TEST_PUBKEY_HEX);
        assert!(name.is_none());
        let error = resolve_publisher_input("localhost").await.unwrap_err();
        assert!(error.to_string().contains("invalid publisher key"));
        assert_eq!(daemon_error_code(&error.to_string()), "invalid_input");
        assert_eq!(
            daemon_error_code(
                "NIP-05 lookup failed for alice@example.com: the domain answered HTTP 404"
            ),
            "nip05_failed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn identity_without_a_profile_is_bare_and_never_verified() {
        let identity = build_identity(TEST_PUBKEY_HEX, None).await;
        assert!(identity.label.is_none() && !identity.nip05_verified);
        assert!(identity.npub.starts_with("npub1"));
        // A claimed name that cannot be a public NIP-05 identifier is kept as
        // an unverified claim only; no network lookup happens for it.
        let claims = serde_json::json!({"name": "Linus", "nip05": "linus@localhost"});
        let identity = build_identity(TEST_PUBKEY_HEX, Some(&claims)).await;
        assert_eq!(identity.claimed_name.as_deref(), Some("Linus"));
        assert!(identity.nip05.is_none() && identity.label.is_none());
    }

    #[test]
    fn trust_list_helpers_add_and_remove_by_key_regardless_of_spelling() {
        let npub = display_publisher(TEST_PUBKEY_HEX);
        assert_eq!(
            trust_list_with(&[], TEST_PUBKEY_HEX),
            Some(vec![npub.clone()]),
            "stored as an npub"
        );
        assert_eq!(
            trust_list_with(std::slice::from_ref(&npub), TEST_PUBKEY_HEX),
            None
        );
        assert_eq!(
            trust_list_with(&[TEST_PUBKEY_HEX.to_owned()], TEST_PUBKEY_HEX),
            None,
            "hex and npub spellings are the same publisher"
        );
        assert_eq!(
            trust_list_without(&[npub, "other".into()], TEST_PUBKEY_HEX),
            Some(vec!["other".to_owned()])
        );
        assert_eq!(trust_list_without(&[], TEST_PUBKEY_HEX), None);
    }

    #[test]
    fn trust_edits_on_disk_round_trip_and_keep_other_keys() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("npack/config.toml");
        assert!(
            trusted_publishers_at(&path)?.is_empty(),
            "absent file = nobody"
        );
        persist_trust_list(&path, &[display_publisher(TEST_PUBKEY_HEX)])?;
        assert_eq!(
            configured_publishers(Vec::new(), &load_config_from(Some(&path))?)?,
            [TEST_PUBKEY_HEX]
        );
        fs::write(
            &path,
            format!("[install]\nuser = true\n[trust]\npublishers = [\"{TEST_PUBKEY_HEX}\"]\n"),
        )?;
        persist_trust_list(&path, &[])?;
        let reloaded = load_config_from(Some(&path))?;
        assert!(reloaded.install.user && reloaded.trust.publishers.is_empty());
        Ok(())
    }

    #[test]
    fn trust_changes_need_explicit_consent() -> Result<()> {
        let never = || -> io::Result<String> { panic!("must not prompt") };
        assert!(confirmation_decision(true, false, never)?, "--yes wins");
        assert!(
            confirmation_decision(false, false, never).is_err(),
            "piped input is never consent"
        );
        assert!(confirmation_decision(false, true, || Ok("y\n".into()))?);
        assert!(confirmation_decision(false, true, || Ok("YES".into()))?);
        for no in ["", "n", "no", "yep", "sure"] {
            assert!(
                !confirmation_decision(false, true, || Ok(no.into()))?,
                "{no:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn daemon_picks_up_trust_edits_made_outside_it_and_does_not_clobber_them() -> Result<()> {
        let dir = tempdir()?;
        let (state, path) = state_with_config_file(dir.path());
        let other = "ee".repeat(32);
        call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": TEST_PUBKEY_HEX }),
        )?;

        // Simulate `npack trust add` run from a shell while the daemon is up.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut list = trusted_publishers_at(&path)?;
        list.extend(trust_list_with(&list, &other).unwrap().pop());
        persist_trust_list(&path, &list)?;

        let seen = call_daemon(&state, "ListTrustedPublishers", serde_json::json!({}))?;
        assert_eq!(
            seen.as_array().unwrap().len(),
            2,
            "external edit is visible"
        );

        // A later daemon edit must keep the externally added publisher.
        call_daemon(
            &state,
            "RemoveTrustedPublisher",
            serde_json::json!({ "publisher": TEST_PUBKEY_HEX }),
        )?;
        let remaining = trusted_publishers_at(&path)?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(normalize_publisher_reference(&remaining[0]), other);
        Ok(())
    }

    #[test]
    fn a_config_file_that_stops_parsing_keeps_the_previous_trust_list() -> Result<()> {
        let dir = tempdir()?;
        let (state, path) = state_with_config_file(dir.path());
        call_daemon(
            &state,
            "AddTrustedPublisher",
            serde_json::json!({ "publisher": TEST_PUBKEY_HEX }),
        )?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, "[trust\npublishers = broken")?;
        assert_eq!(state.config().trust.publishers.len(), 1);
        Ok(())
    }

    fn listed_app() -> AppMetadata {
        AppMetadata {
            summary: Some("A friendly greeting".into()),
            description: Some("Prints a greeting.\nTwo lines.".into()),
            homepage: Some("https://example.com/hello".into()),
            license: Some("MIT OR Apache-2.0".into()),
            categories: vec!["Utility".into(), "Education".into()],
            screenshots: vec!["https://example.com/shot.png".into()],
            release_date: Some("2026-01-15".into()),
            icon_blob: Some(IconBlob {
                url: "https://cdn.example.com/abc".into(),
                sha256: "ab".repeat(32),
            }),
            ..AppMetadata::default()
        }
    }

    fn signed_release_with_app(app: AppMetadata) -> Result<(Event, Manifest)> {
        let keys = Keys::generate();
        let mut manifest = sample_manifest_with_app(app);
        manifest.publisher = keys.public_key().to_hex();
        manifest.sha256 = "ab".repeat(32);
        manifest.artifact_event = Some("11".repeat(32));
        let event =
            sign_release_event(&manifest, &keys.secret_key().to_secret_hex(), 1_700_000_000)?;
        Ok((event, manifest))
    }

    #[test]
    fn app_listing_round_trips_through_a_signed_release_event() -> Result<()> {
        let (event, manifest) = signed_release_with_app(listed_app())?;
        assert!(release_event_is_v1(&event));
        verify_release_event(&event, &manifest)?;
        let app = app_metadata_from_event(&event);
        assert_eq!(app.summary.as_deref(), Some("A friendly greeting"));
        assert_eq!(
            app.description.as_deref(),
            Some("Prints a greeting.\nTwo lines.")
        );
        assert_eq!(app.categories, ["Utility", "Education"]);
        assert_eq!(app.icon_blob, listed_app().icon_blob);
        assert_eq!(
            AppListing::from_app(
                &manifest_from_release(&event, Path::new("a.npk"), &manifest.sha256)?.app
            ),
            AppListing::from_app(&listed_app())
        );
        Ok(())
    }

    #[test]
    fn a_manifest_without_a_listing_publishes_no_listing_tags() -> Result<()> {
        let (event, _) = signed_release_with_app(AppMetadata::default())?;
        assert!(!event_has_app_tags(&event));
        assert!(AppListing::from_app(&app_metadata_from_event(&event)).is_empty());
        Ok(())
    }

    #[test]
    fn old_events_without_listing_tags_still_verify_against_a_newer_manifest() -> Result<()> {
        let (event, mut manifest) = signed_release_with_app(AppMetadata::default())?;
        manifest.app = listed_app();
        verify_release_event(&event, &manifest)?;
        // But an event that does carry a listing must agree with the manifest.
        let (event, mut manifest) = signed_release_with_app(listed_app())?;
        manifest.app.summary = Some("Something else".into());
        assert!(verify_release_event(&event, &manifest).is_err());
        Ok(())
    }

    #[test]
    fn hostile_listing_tags_are_cleaned_or_dropped_never_fatal() -> Result<()> {
        let keys = Keys::generate();
        let tag =
            |parts: &[&str]| Tag::parse(parts.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        let event = EventBuilder::new(Kind::Custom(RELEASE_KIND), "x")
            .tags([
                tag(&["d", "hello/1.0.0/any"])?,
                tag(&["v", PROTOCOL_VERSION])?,
                tag(&["name", "hello"])?,
                tag(&["version", "1.0.0"])?,
                tag(&["os", "any"])?,
                tag(&["arch", "any"])?,
                tag(&["format", "npk"])?,
                tag(&["x", &"cd".repeat(32)])?,
                tag(&["artifact", &"11".repeat(32)])?,
                tag(&["summary", "Totally\u{202e}safe\u{0}\u{1b}[31m app"])?,
                tag(&["description", &"d".repeat(MAX_DESCRIPTION_CHARS * 2)])?,
                tag(&["homepage", "javascript:alert(1)"])?,
                tag(&["screenshot", "file:///etc/passwd"])?,
                tag(&["screenshot", "https://ok.example/x.png"])?,
                tag(&["category", "has space"])?,
                tag(&["category", "Fine"])?,
                tag(&["release-date", "yesterday"])?,
                tag(&["icon", "http://x/y", "nothex"])?,
            ])
            .finalize(&keys)?;
        assert!(release_event_is_v1(&event));
        let app = app_metadata_from_event(&event);
        assert_eq!(app.summary.as_deref(), Some("Totallysafe[31m app"));
        assert_eq!(
            app.description.unwrap().chars().count(),
            MAX_DESCRIPTION_CHARS
        );
        assert_eq!(app.homepage, None, "non-http URLs are dropped");
        assert_eq!(app.screenshots, ["https://ok.example/x.png"]);
        assert_eq!(app.categories, ["Fine"]);
        assert_eq!(app.release_date, None);
        assert_eq!(app.icon_blob, None, "an icon with a bad hash is dropped");
        // The release is still perfectly installable metadata.
        manifest_from_release(&event, Path::new("a.npk"), &"cd".repeat(32))?;
        Ok(())
    }

    #[test]
    fn release_notes_support_link_and_sizes_round_trip_and_do_not_break_verification() -> Result<()>
    {
        let mut app = listed_app();
        app.release_notes = Some("Fixes a crash.\nStarts faster.".into());
        app.support_url = Some("https://example.com/help".into());
        app.download_size = Some(12_345);
        app.installed_size = Some(54_321);
        let (event, manifest) = signed_release_with_app(app.clone())?;
        assert!(release_event_is_v1(&event));
        let read = app_metadata_from_event(&event);
        assert_eq!(read.release_notes, app.release_notes);
        assert_eq!(read.support_url, app.support_url);
        assert_eq!(read.download_size, Some(12_345));
        assert_eq!(read.installed_size, Some(54_321));
        // The manifest written before publishing has no sizes; it must still
        // match the event, but a different note must not.
        let mut before = manifest.clone();
        before.app.download_size = None;
        before.app.installed_size = None;
        verify_release_event(&event, &before)?;
        before.app.release_notes = Some("something else".into());
        assert!(verify_release_event(&event, &before).is_err());
        Ok(())
    }

    #[test]
    fn bad_notes_support_links_and_sizes_in_someone_elses_event_are_dropped() -> Result<()> {
        let keys = Keys::generate();
        let (event, _) = signed_release_with_app(AppMetadata::default())?;
        let mut tags: Vec<Tag> = event.tags.iter().cloned().collect();
        for tag in [
            ["support", "ftp://example.com/help"],
            ["download-size", "lots"],
            ["installed-size", "0"],
            ["release-notes", "fine notes"],
        ] {
            tags.push(Tag::parse(tag)?);
        }
        let odd = EventBuilder::new(Kind::Custom(RELEASE_KIND), "x")
            .tags(tags)
            .finalize(&keys)?;
        let app = app_metadata_from_event(&odd);
        assert_eq!(app.support_url, None);
        assert_eq!(app.download_size, None);
        assert_eq!(app.installed_size, None);
        assert_eq!(app.release_notes.as_deref(), Some("fine notes"));
        let mut huge: Vec<Tag> = event.tags.iter().cloned().collect();
        huge.push(Tag::parse(["download-size", &u64::MAX.to_string()])?);
        let huge = EventBuilder::new(Kind::Custom(RELEASE_KIND), "x")
            .tags(huge)
            .finalize(&keys)?;
        assert_eq!(app_metadata_from_event(&huge).download_size, None);
        // And a repeated singleton still invalidates the release.
        let mut doubled: Vec<Tag> = event.tags.iter().cloned().collect();
        doubled.push(Tag::parse(["download-size", "1"])?);
        doubled.push(Tag::parse(["download-size", "2"])?);
        let doubled = EventBuilder::new(Kind::Custom(RELEASE_KIND), "x")
            .tags(doubled)
            .finalize(&keys)?;
        assert!(!release_event_is_v1(&doubled));
        Ok(())
    }

    #[test]
    fn publishing_rejects_unsafe_notes_and_support_links() {
        let bad = |edit: fn(&mut AppMetadata)| {
            let mut app = listed_app();
            edit(&mut app);
            validate_app_metadata(&app).is_err()
        };
        assert!(bad(|a| a.support_url = Some("javascript:alert(1)".into())));
        assert!(bad(
            |a| a.release_notes = Some("x".repeat(MAX_RELEASE_NOTES_CHARS + 1))
        ));
    }

    #[test]
    fn the_installed_size_is_the_sum_of_the_regular_files() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("src");
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin/a"), vec![0u8; 1000])?;
        fs::write(source.join("b"), vec![0u8; 234])?;
        let npk = dir.path().join("x.npk");
        pack_npk(&source, &npk)?;
        assert_eq!(installed_size_of(&npk)?, 1234);
        Ok(())
    }

    #[test]
    fn a_missing_listing_is_called_out_at_publish_time() {
        let manifest = |app: AppMetadata, kind: Option<&str>| Manifest {
            kind: kind.map(str::to_owned),
            ..sample_manifest_with_app(app)
        };
        let warnings = listing_warnings(&manifest(AppMetadata::default(), None));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("no summary or categories"));
        let only_summary = AppMetadata {
            summary: Some("x".into()),
            ..AppMetadata::default()
        };
        assert!(listing_warnings(&manifest(only_summary, None))[0].contains("no categories"));
        assert!(listing_warnings(&manifest(listed_app(), None)).is_empty());
        // A Nix recipe is not shown in a store, so it is not nagged.
        assert!(listing_warnings(&manifest(AppMetadata::default(), Some("nix-recipe"))).is_empty());
    }

    #[test]
    fn a_republished_release_replaces_the_older_event_instead_of_duplicating() -> Result<()> {
        let keys = Keys::generate();
        let secret = keys.secret_key().to_secret_hex();
        let mut manifest = sample_manifest_with_app(AppMetadata::default());
        manifest.publisher = keys.public_key().to_hex();
        manifest.sha256 = "ab".repeat(32);
        manifest.artifact_event = Some("11".repeat(32));
        let old = sign_release_event(&manifest, &secret, 1_700_000_000)?;
        manifest.app = listed_app();
        let new = sign_release_event(&manifest, &secret, 1_700_000_500)?;
        let mut other_version = manifest.clone();
        other_version.version = "2.0.0".into();
        let other = sign_release_event(&other_version, &secret, 1_700_000_100)?;
        // Whatever order they arrive in, the newer event wins and other
        // versions are untouched.
        for events in [
            vec![old.clone(), other.clone(), new.clone()],
            vec![new.clone(), old.clone(), other.clone()],
        ] {
            let kept = newest_per_release(events);
            assert_eq!(kept.len(), 2);
            assert!(kept.iter().any(|e| e.id == new.id));
            assert!(kept.iter().all(|e| e.id != old.id));
            assert!(kept.iter().any(|e| e.id == other.id));
        }
        Ok(())
    }

    #[test]
    fn uncategorised_packages_can_be_listed_and_counted() {
        let result = |name: &str, categories: &[&str]| SearchResult {
            release_event_id: String::new(),
            publisher: "p".into(),
            name: name.into(),
            version: "1.0.0".into(),
            sha256: String::new(),
            content: String::new(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            app: (!categories.is_empty()).then(|| AppListing {
                categories: categories.iter().map(|c| (*c).to_owned()).collect(),
                ..AppListing::default()
            }),
            published_at: 0,
            compatible: true,
            details: None,
            provides: vec![],
        };
        let all = vec![result("a", &["Tools"]), result("b", &[]), result("c", &[])];
        assert_eq!(uncategorised_count(&all), 2);
        let only = apply_search_options(
            all.clone(),
            &SearchOptions {
                uncategorised: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(
            only.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["b", "c"]
        );
        // An explicit category wins over the flag.
        let both = apply_search_options(
            all,
            &SearchOptions {
                category: Some("tools".into()),
                uncategorised: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(both.len(), 1);
    }

    #[test]
    fn release_details_summarise_what_installing_does() -> Result<()> {
        let keys = Keys::generate();
        let (event, mut manifest) = signed_release_with_app(AppMetadata::default())?;
        assert_eq!(release_details(&event), None);
        manifest.publisher = keys.public_key().to_hex();
        manifest.repo = Some(format!("30617:{}:hello", "11".repeat(32)));
        manifest.commit = Some("abc123".into());
        manifest.runtime_requires = vec!["libc.so.6".into()];
        manifest.post_install = vec![PostInstallAction {
            action: "register-service".into(),
            path: "lib/systemd/user/hello.service".into(),
        }];
        manifest.dependencies = vec![Dependency {
            publisher: None,
            name: "helper".into(),
            requirement: ">=1.0.0".into(),
        }];
        let event = sign_release_event(&manifest, &keys.secret_key().to_secret_hex(), 1)?;
        let details = release_details(&event).unwrap();
        assert_eq!(details.commit.as_deref(), Some("abc123"));
        assert_eq!(details.requires, ["libc.so.6"]);
        assert_eq!(details.depends, ["helper >=1.0.0"]);
        assert_eq!(
            details.post_install,
            ["register-service lib/systemd/user/hello.service"]
        );
        Ok(())
    }

    #[test]
    fn duplicate_singleton_listing_tags_make_a_release_invalid() -> Result<()> {
        let keys = Keys::generate();
        let (event, _) = signed_release_with_app(listed_app())?;
        let mut tags: Vec<Tag> = event.tags.iter().cloned().collect();
        tags.push(Tag::parse(["summary", "second summary"])?);
        let doubled = EventBuilder::new(Kind::Custom(RELEASE_KIND), "x")
            .tags(tags)
            .finalize(&keys)?;
        assert!(!release_event_is_v1(&doubled));
        assert!(manifest_from_release(&doubled, Path::new("a.npk"), &"ab".repeat(32)).is_err());
        Ok(())
    }

    #[test]
    fn publishing_rejects_unsafe_or_oversized_listings() {
        let bad = |edit: fn(&mut AppMetadata)| {
            let mut app = listed_app();
            edit(&mut app);
            validate_app_metadata(&app).is_err()
        };
        assert!(!bad(|_| {}));
        assert!(bad(|a| a.homepage = Some("javascript:alert(1)".into())));
        assert!(bad(|a| a.screenshots = vec!["file:///etc/passwd".into()]));
        assert!(bad(|a| a.summary = Some("two\nlines".into())));
        assert!(bad(|a| a.summary = Some("x".repeat(MAX_SUMMARY_CHARS + 1))));
        assert!(bad(
            |a| a.description = Some("x".repeat(MAX_DESCRIPTION_CHARS + 1))
        ));
        assert!(bad(|a| a.categories = vec!["c".into(); MAX_CATEGORIES + 1]));
        assert!(bad(
            |a| a.categories = vec!["a".repeat(MAX_CATEGORY_CHARS + 1)]
        ));
        assert!(bad(
            |a| a.screenshots = vec!["https://e.com/s.png".into(); MAX_SCREENSHOTS + 1]
        ));
        assert!(bad(|a| a.icon_blob = Some(IconBlob {
            url: "https://e.com/i".into(),
            sha256: "zz".into()
        })));
    }

    #[test]
    fn icons_are_identified_by_their_bytes() {
        assert_eq!(
            icon_media_type(b"\x89PNG\r\n\x1a\nrest").unwrap(),
            "image/png"
        );
        assert_eq!(
            icon_media_type(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>")
                .unwrap(),
            "image/svg+xml"
        );
        assert_eq!(icon_media_type(b"  <svg/>").unwrap(), "image/svg+xml");
        for bad in [&b"GIF89a"[..], b"<html><svg>", b"#!/bin/sh", b""] {
            assert!(icon_media_type(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_icon_can_be_read_out_of_a_packed_npk_within_the_size_limit() -> Result<()> {
        let dir = tempdir()?;
        let source = dir.path().join("src");
        fs::create_dir_all(source.join("share/icons"))?;
        fs::write(source.join("share/icons/hello.png"), b"\x89PNG\r\n\x1a\nxx")?;
        fs::write(source.join("big.png"), vec![0u8; 4096])?;
        let npk = dir.path().join("hello.npk");
        pack_npk(&source, &npk)?;
        assert_eq!(
            read_npk_file(&npk, Path::new("share/icons/hello.png"), MAX_ICON_BYTES)?,
            b"\x89PNG\r\n\x1a\nxx"
        );
        assert!(
            read_npk_file(&npk, Path::new("big.png"), 100)
                .unwrap_err()
                .to_string()
                .contains("limit")
        );
        assert!(read_npk_file(&npk, Path::new("missing.png"), 100).is_err());
        assert!(
            read_npk_file(&npk, Path::new("share"), 100).is_err(),
            "directories are refused"
        );
        Ok(())
    }

    #[test]
    fn search_finds_apps_by_summary_and_category_and_returns_the_listing() -> Result<()> {
        let dir = tempdir()?;
        let (event, _) = signed_release_with_app(listed_app())?;
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 1,
                releases: vec![event],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let search = |query: &str| {
            runtime.block_on(search_matching_releases(
                query,
                &[],
                &[],
                None,
                false,
                false,
                dir.path(),
            ))
        };
        for query in ["hello", "greeting", "educat"] {
            let results = search(query)?;
            assert_eq!(results.len(), 1, "{query}");
            let listing = results[0].app.as_ref().unwrap();
            assert_eq!(listing.summary.as_deref(), Some("A friendly greeting"));
            assert_eq!(
                listing.icon.as_ref().unwrap().url,
                "https://cdn.example.com/abc"
            );
        }
        assert!(search("nomatch")?.is_empty());
        let json = serde_json::to_value(&search("hello")?)?;
        assert_eq!(
            json[0]["app"]["categories"],
            serde_json::json!(["Utility", "Education"])
        );
        Ok(())
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nFAKEICON";

    fn http_bytes(body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[test]
    fn hosted_icon_signs_the_hash_of_the_packaged_icon() -> Result<()> {
        let icon = hosted_icon("https://raw.githubusercontent.com/o/r/v1/icon.svg", PNG)?;
        assert_eq!(
            icon.url,
            "https://raw.githubusercontent.com/o/r/v1/icon.svg"
        );
        assert_eq!(icon.sha256, hex::encode(Sha256::digest(PNG)));
        assert!(hosted_icon("http://example.com/icon.png", PNG).is_err());
        assert!(hosted_icon("not a url", PNG).is_err());
        Ok(())
    }

    fn icon_for(base: &str, bytes: &[u8]) -> IconBlob {
        IconBlob {
            url: format!("{base}/blob"),
            sha256: hex::encode(Sha256::digest(bytes)),
        }
    }

    #[tokio::test]
    async fn icon_fetch_accepts_only_bytes_matching_the_signed_hash() -> Result<()> {
        let base = serve_http_once(http_bytes(PNG)).await;
        assert_eq!(fetch_icon_bytes(&icon_for(&base, PNG), false).await?, PNG);

        let base = serve_http_once(http_bytes(PNG)).await;
        let mut wrong = icon_for(&base, PNG);
        wrong.sha256 = "00".repeat(32);
        let error = fetch_icon_bytes(&wrong, false).await.unwrap_err();
        assert!(error.to_string().contains("signed SHA-256"), "{error}");

        // Right hash but not an image: still refused.
        let html = b"<html><script>alert(1)</script></html>";
        let base = serve_http_once(http_bytes(html)).await;
        assert!(
            fetch_icon_bytes(&icon_for(&base, html), false)
                .await
                .is_err()
        );

        let big = vec![b'a'; MAX_ICON_BYTES + 1];
        let base = serve_http_once(http_bytes(&big)).await;
        let error = fetch_icon_bytes(&icon_for(&base, &big), false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("larger than"));

        let base = serve_http_once(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )
        .await;
        let error = fetch_icon_bytes(&icon_for(&base, PNG), false)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("302"),
            "redirects are not followed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn secure_icon_fetch_refuses_non_public_or_non_https_urls() {
        let icon = |url: &str| IconBlob {
            url: url.into(),
            sha256: "ab".repeat(32),
        };
        for url in [
            "http://cdn.example.com/blob",
            "https://127.0.0.1/blob",
            "https://[::1]/blob",
            "https://localhost/blob",
            "https://printer.local/blob",
            "https://cdn.example.com:8443/blob",
            "https://169.254.169.254/latest/meta-data",
        ] {
            let error = fetch_icon_bytes(&icon(url), true).await.unwrap_err();
            assert!(
                error.to_string().contains("public domain"),
                "{url}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn get_icon_serves_a_verified_cache_entry_and_ignores_a_tampered_one() -> Result<()> {
        use base64::Engine;
        let dir = tempdir()?;
        let mut app = listed_app();
        app.icon_blob = Some(IconBlob {
            url: "https://cdn.example.com/blob".into(),
            sha256: hex::encode(Sha256::digest(PNG)),
        });
        let (event, _) = signed_release_with_app(app)?;
        let id = event.id.to_hex();
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 1,
                releases: vec![event],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let cache = dir
            .path()
            .join("icons")
            .join(hex::encode(Sha256::digest(PNG)));
        fs::create_dir_all(cache.parent().unwrap())?;
        fs::write(&cache, PNG)?;

        let reply = get_icon_at(dir.path(), &id, true).await?;
        assert_eq!(reply["media_type"], "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(reply["data"].as_str().unwrap())?,
            PNG
        );

        // A corrupted cache file is not served; with no network it just fails.
        fs::write(&cache, b"\x89PNG\r\n\x1a\nTAMPERED")?;
        assert!(get_icon_at(dir.path(), &id, true).await.is_err());

        let error = get_icon_at(dir.path(), &"00".repeat(32), true)
            .await
            .unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "not_found");
        Ok(())
    }

    #[tokio::test]
    async fn get_icon_reports_a_release_without_an_icon() -> Result<()> {
        let dir = tempdir()?;
        let (event, _) = signed_release_with_app(AppMetadata::default())?;
        let id = event.id.to_hex();
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 1,
                releases: vec![event],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let error = get_icon_at(dir.path(), &id, true).await.unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "no_icon");
        Ok(())
    }

    fn status(
        reference: &str,
        current: &str,
        available: Option<&str>,
        revoked: Option<&str>,
    ) -> UpdateStatus {
        UpdateStatus {
            reference: reference.into(),
            current_version: current.into(),
            available_version: available.map(str::to_owned),
            revoked: revoked.map(str::to_owned),
            release_notes: None,
            download_size: None,
            required_capabilities: Vec::new(),
        }
    }

    #[test]
    fn nothing_to_report_means_no_notification_and_a_cleared_record() {
        let (notice, record) = update_notice(
            &[status("npub1x/hello", "1.0.0", None, None)],
            "update old 1 -> 2",
        );
        assert_eq!(notice, None);
        assert_eq!(
            record, "",
            "the record is cleared so a later update announces again"
        );
    }

    #[test]
    fn a_new_update_is_announced_once_until_something_changes() {
        let updates = [status("npub1x/hello", "1.0.0", Some("1.1.0"), None)];
        let (notice, record) = update_notice(&updates, "");
        let notice = notice.expect("first sighting notifies");
        assert_eq!(notice.title, "1 software update(s) available");
        assert_eq!(notice.body, "hello 1.0.0 -> 1.1.0");
        assert!(!notice.urgent);

        let (again, same) = update_notice(&updates, &record);
        assert_eq!(again, None, "the timer must not repeat itself");
        assert_eq!(same, record);

        // One of two updates gets installed: nothing new, so stay quiet.
        let two = [
            status("npub1x/hello", "1.0.0", Some("1.1.0"), None),
            status("npub1x/world", "2.0.0", Some("2.1.0"), None),
        ];
        let (_, two_record) = update_notice(&two, "");
        assert_eq!(update_notice(&updates, &two_record).0, None);
        // A further update appears: announce again.
        assert!(update_notice(&two, &record).0.is_some());
    }

    #[test]
    fn a_revoked_install_is_urgent_and_explains_why() {
        let statuses = [
            status(
                "npub1x/hello",
                "1.0.0",
                Some("1.0.1"),
                Some("signing key leaked"),
            ),
            status("npub1x/world", "2.0.0", Some("2.1.0"), None),
        ];
        let notice = update_notice(&statuses, "").0.unwrap();
        assert!(notice.urgent);
        assert_eq!(
            notice.title,
            "1 installed package(s) revoked by their publisher"
        );
        assert!(
            notice
                .body
                .contains("hello 1.0.0 was revoked by its publisher: signing key leaked")
        );
        assert!(notice.body.contains("world 2.0.0 -> 2.1.0"));
    }

    #[test]
    fn long_notifications_are_truncated_and_markup_is_escaped() {
        let many: Vec<UpdateStatus> = (0..12)
            .map(|i| status(&format!("npub1x/pkg{i}"), "1.0.0", Some("2.0.0"), None))
            .collect();
        let notice = update_notice(&many, "").0.unwrap();
        assert_eq!(notice.body.lines().count(), 9);
        assert!(notice.body.ends_with("and 4 more"));
        assert_eq!(
            escape_notification_markup("<b>x</b> & y"),
            "&lt;b&gt;x&lt;/b&gt; &amp; y"
        );
    }

    #[test]
    fn only_the_publishers_own_exact_revocation_marks_an_install_revoked() -> Result<()> {
        let keys = Keys::generate();
        let secret = keys.secret_key().to_secret_hex();
        let mut manifest = sample_manifest_with_app(AppMetadata::default());
        manifest.publisher = keys.public_key().to_hex();
        manifest.sha256 = "ab".repeat(32);
        manifest.artifact_event = Some("11".repeat(32));
        let release = sign_release_event(&manifest, &secret, 1_700_000_000)?;
        let revocation = sign_revocation_event(&release, &secret, "security issue", 1_700_000_001)?;
        let installed = InstalledPackage {
            publisher: manifest.publisher.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            sha256: manifest.sha256.clone(),
            artifact: "a.npk".into(),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![],
            runtime_requires: vec![],
            provides: vec![],
        };
        assert_eq!(
            installed_revocation_reason(&installed, std::slice::from_ref(&revocation)).as_deref(),
            Some("security issue")
        );
        // A different version, artifact hash or package is not revoked.
        for edit in [
            (|p: &mut InstalledPackage| p.version = "9.9.9".into()) as fn(&mut InstalledPackage),
            |p| p.sha256 = "cd".repeat(32),
            |p| p.name = "other".into(),
        ] {
            let mut other = installed.clone();
            edit(&mut other);
            assert_eq!(
                installed_revocation_reason(&other, std::slice::from_ref(&revocation)),
                None
            );
        }
        // A revocation signed by someone else never counts.
        let stranger = Keys::generate();
        let mut impostor = installed.clone();
        impostor.publisher = stranger.public_key().to_hex();
        assert_eq!(installed_revocation_reason(&impostor, &[revocation]), None);
        Ok(())
    }

    /// Packs and installs one version of a signed test package into `root`,
    /// the way a remote install would: archive stored as `artifact`, the
    /// signed release event cached.
    fn install_test_version(
        dir: &Path,
        root: &Path,
        keys: &Keys,
        version: &str,
    ) -> Result<Manifest> {
        let source = dir.join(format!("src-{version}"));
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin/app"), format!("app {version}"))?;
        let download = dir.join(format!("download-{version}"));
        fs::create_dir_all(&download)?;
        pack_npk(&source, &download.join("artifact"))?;
        let mut manifest = sample_manifest_with_app(AppMetadata::default());
        manifest.publisher = keys.public_key().to_hex();
        manifest.name = "app".into();
        manifest.version = version.into();
        manifest.artifact = "artifact".into();
        manifest.sha256 = hash_file(&download.join("artifact"))?;
        manifest.artifact_event = Some("11".repeat(32));
        let event =
            sign_release_event(&manifest, &keys.secret_key().to_secret_hex(), 1_700_000_000)?;
        cache_release(root, &event)?;
        install_with_capabilities_at(
            &manifest,
            &download.join("manifest.json"),
            Some(root),
            None,
            false,
            &[],
        )?;
        Ok(manifest)
    }

    fn installed_version(root: &Path) -> Result<String> {
        Ok(installed_packages(Some(root))?
            .first()
            .context("nothing installed")?
            .version
            .clone())
    }

    fn app_file(root: &Path) -> Result<String> {
        Ok(fs::read_to_string(root.join("packages/bin/app"))?)
    }

    #[test]
    fn upgrades_are_recorded_and_can_be_rolled_back_and_forward_offline() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        let reference = format!("{}/app", keys.public_key().to_hex());

        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        install_test_version(dir.path(), &root, &keys, "2.0.0")?;
        assert_eq!(
            (installed_version(&root)?, app_file(&root)?),
            ("2.0.0".into(), "app 2.0.0".into())
        );
        let actions: Vec<String> = load_history(&root).into_iter().map(|e| e.action).collect();
        assert_eq!(actions, ["install", "upgrade"]);

        let (from, to) = rollback_package_at(&reference, Some(&root), false, &[])?;
        assert_eq!(
            (from.version.as_str(), to.version.as_str()),
            ("2.0.0", "1.0.0")
        );
        assert_eq!(
            (installed_version(&root)?, app_file(&root)?),
            ("1.0.0".into(), "app 1.0.0".into())
        );
        assert_eq!(load_history(&root).last().unwrap().action, "rollback");
        assert!(
            !root
                .join("rollback-staging")
                .join(std::process::id().to_string())
                .exists()
        );

        // Running it again switches forward.
        rollback_package_at(&reference, Some(&root), false, &[])?;
        assert_eq!(
            (installed_version(&root)?, app_file(&root)?),
            ("2.0.0".into(), "app 2.0.0".into())
        );
        Ok(())
    }

    #[test]
    fn rollback_refuses_when_there_is_nothing_to_go_back_to() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        let reference = format!("{}/app", keys.public_key().to_hex());
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        let error = rollback_package_at(&reference, Some(&root), false, &[]).unwrap_err();
        assert_eq!(
            daemon_error_code(&error.to_string()),
            "no_rollback",
            "{error}"
        );
        let error = rollback_package_at("nobody/else", Some(&root), false, &[]).unwrap_err();
        assert!(error.to_string().contains("is not installed"));
        assert_eq!(installed_version(&root)?, "1.0.0");
        Ok(())
    }

    #[test]
    fn rollback_leaves_the_install_alone_if_the_stored_archive_or_metadata_is_bad() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        let hex = keys.public_key().to_hex();
        let reference = format!("{hex}/app");
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        install_test_version(dir.path(), &root, &keys, "2.0.0")?;
        let stored = root.join("packages").join(&hex).join("app/1.0.0/artifact");

        let good = fs::read(&stored)?;
        fs::write(&stored, b"tampered")?;
        let error = rollback_package_at(&reference, Some(&root), false, &[]).unwrap_err();
        assert!(error.to_string().contains("no longer matches"), "{error}");
        assert_eq!(daemon_error_code(&error.to_string()), "rollback_blocked");
        fs::remove_file(&stored)?;
        let error = rollback_package_at(&reference, Some(&root), false, &[]).unwrap_err();
        assert!(error.to_string().contains("is gone"), "{error}");

        fs::write(&stored, &good)?;
        fs::remove_dir_all(root.join("metadata"))?;
        let error = rollback_package_at(&reference, Some(&root), false, &[]).unwrap_err();
        assert!(
            error.to_string().contains("cannot be verified offline"),
            "{error}"
        );
        assert!(
            available_rollbacks(&root)?.is_empty(),
            "the GUI is not offered a rollback that cannot work"
        );
        assert_eq!(
            (installed_version(&root)?, app_file(&root)?),
            ("2.0.0".into(), "app 2.0.0".into())
        );
        Ok(())
    }

    #[test]
    fn rollback_will_not_break_a_package_that_depends_on_the_newer_version() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        let hex = keys.public_key().to_hex();
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        install_test_version(dir.path(), &root, &keys, "2.0.0")?;
        let mut packages = installed_packages(Some(&root))?;
        packages.push(InstalledPackage {
            publisher: "someone".into(),
            name: "needs-new-app".into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: "x".into(),
            format: default_format(),
            app_id: None,
            dependencies: vec![Dependency {
                publisher: Some(hex.clone()),
                name: "app".into(),
                requirement: ">=2.0.0".into(),
            }],
            conflicts: vec![],
            files: vec![],
            runtime_requires: vec![],
            provides: vec![],
        });
        fs::write(root.join("installed.json"), serde_json::to_vec(&packages)?)?;
        let error =
            rollback_package_at(&format!("{hex}/app"), Some(&root), false, &[]).unwrap_err();
        assert!(error.to_string().contains("cannot roll back"), "{error}");
        assert_eq!(
            installed_packages(Some(&root))?
                .iter()
                .find(|p| p.name == "app")
                .unwrap()
                .version,
            "2.0.0"
        );
        Ok(())
    }

    #[test]
    fn removal_is_recorded_in_history() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        let hex = keys.public_key().to_hex();
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        remove_package_at(&format!("{hex}/app"), Some(&root), false)?;
        let last = load_history(&root).pop().unwrap();
        assert_eq!(last.action, "remove");
        assert_eq!(last.from.unwrap().version, "1.0.0");
        assert!(last.to.is_none());
        Ok(())
    }

    #[test]
    fn history_helpers_classify_changes_and_pick_the_replaced_version() {
        let v = |version: &str, hash: &str| HistoryVersion {
            version: version.into(),
            sha256: hash.repeat(32),
        };
        assert_eq!(history_action(None, &v("1.0.0", "aa")), "install");
        assert_eq!(
            history_action(Some(&v("1.0.0", "aa")), &v("1.1.0", "bb")),
            "upgrade"
        );
        assert_eq!(
            history_action(Some(&v("1.1.0", "bb")), &v("1.0.0", "aa")),
            "downgrade"
        );
        assert_eq!(
            history_action(Some(&v("1.0.0", "aa")), &v("1.0.0", "bb")),
            "reinstall"
        );

        let entry = |from: Option<HistoryVersion>, to: HistoryVersion| HistoryEntry {
            at: 1,
            action: "x".into(),
            publisher: "p".into(),
            name: "n".into(),
            from,
            to: Some(to),
        };
        let installed = |version: &str, hash: &str| InstalledPackage {
            publisher: "p".into(),
            name: "n".into(),
            version: version.into(),
            sha256: hash.repeat(32),
            artifact: "a".into(),
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files: vec![],
            runtime_requires: vec![],
            provides: vec![],
        };
        let history = vec![
            entry(None, v("1.0.0", "aa")),
            entry(Some(v("1.0.0", "aa")), v("2.0.0", "bb")),
        ];
        assert_eq!(
            rollback_target(&history, &installed("2.0.0", "bb")),
            Some(v("1.0.0", "aa"))
        );
        assert_eq!(
            rollback_target(&history, &installed("1.0.0", "aa")),
            None,
            "a fresh install has nothing before it"
        );
        assert_eq!(
            rollback_target(&history, &installed("2.0.0", "cc")),
            None,
            "a different archive is not that entry"
        );
    }

    #[test]
    fn history_survives_garbage_lines_and_formats_utc_dates() -> Result<()> {
        let dir = tempdir()?;
        let entry = HistoryEntry {
            at: 1_700_000_000,
            action: "install".into(),
            publisher: "p".into(),
            name: "n".into(),
            from: None,
            to: Some(HistoryVersion {
                version: "1.0.0".into(),
                sha256: "aa".repeat(32),
            }),
        };
        append_history(dir.path(), &entry);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(history_path(dir.path()))?;
        writeln!(file, "not json")?;
        drop(file);
        append_history(dir.path(), &entry);
        assert_eq!(load_history(dir.path()), vec![entry.clone(), entry]);
        assert_eq!(format_utc(0), "1970-01-01 00:00");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14 22:13");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00");
        Ok(())
    }

    fn browse_release(
        keys: &Keys,
        name: &str,
        categories: &[&str],
        platforms: &[&str],
        created_at: u64,
        os: &str,
    ) -> Result<Event> {
        let mut manifest = sample_manifest_with_app(AppMetadata {
            summary: Some(format!("{name} summary")),
            categories: categories.iter().map(|c| (*c).to_owned()).collect(),
            ..AppMetadata::default()
        });
        manifest.publisher = keys.public_key().to_hex();
        manifest.name = name.into();
        manifest.sha256 = "ab".repeat(32);
        manifest.artifact_event = Some("11".repeat(32));
        manifest.os = os.into();
        manifest.platforms = platforms.iter().map(|p| (*p).to_owned()).collect();
        sign_release_event(&manifest, &keys.secret_key().to_secret_hex(), created_at)
    }

    fn browse_catalogue(dir: &Path) -> Result<(Keys, Keys)> {
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let releases = vec![
            browse_release(
                &alice,
                "zebra",
                &["Utility", "Games"],
                &["omamobile"],
                300,
                "any",
            )?,
            browse_release(&alice, "apple", &["utility"], &[], 100, "any")?,
            browse_release(
                &bob,
                "mango",
                &["Games"],
                &["omamobile", "omarchy"],
                200,
                "any",
            )?,
            browse_release(&bob, "winonly", &["Utility"], &[], 400, "plan9")?,
            browse_release(&bob, "nolisting", &[], &[], 500, "any")?,
        ];
        save_catalogue(
            dir,
            &Catalogue {
                created_at: 1,
                releases,
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        Ok((alice, bob))
    }

    fn names(value: &serde_json::Value) -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn browse_filters_by_category_case_insensitively_orders_and_pages() -> Result<()> {
        let dir = tempdir()?;
        browse_catalogue(dir.path())?;
        let state = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ));
        let search = |extra: serde_json::Value| -> Result<serde_json::Value> {
            let mut params = serde_json::json!({
                "query": "", "store": dir.path(), "include_untrusted": true, "host_only": true
            });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            call_daemon(&state, "Search", params)
        };

        // An empty query lists everything installable on this host.
        let mut all = names(&search(serde_json::json!({}))?);
        all.sort();
        assert_eq!(
            all,
            ["apple", "mango", "nolisting", "zebra"],
            "winonly is for another OS"
        );

        // A platform filter keeps only releases that name it.
        let phone = search(serde_json::json!({"platform": "omamobile", "sort": "name"}))?;
        assert_eq!(names(&phone), ["mango", "zebra"]);
        let desktop = search(serde_json::json!({"platform": "desktop"}))?;
        assert!(names(&desktop).is_empty());

        let utility = search(serde_json::json!({"category": "UTILITY", "sort": "name"}))?;
        assert_eq!(
            names(&utility),
            ["apple", "zebra"],
            "spelling variants are one category"
        );
        assert_eq!(utility[0]["app"]["summary"], "apple summary");

        let recent = search(serde_json::json!({"sort": "recent"}))?;
        assert_eq!(names(&recent), ["nolisting", "zebra", "mango", "apple"]);

        let page = search(serde_json::json!({"sort": "recent", "limit": 2, "offset": 1}))?;
        assert_eq!(names(&page), ["zebra", "mango"]);
        assert!(names(&search(serde_json::json!({"category": "nothing"}))?).is_empty());

        // Not filtering by host shows the other-OS release, flagged as such.
        let everything = search(serde_json::json!({"host_only": false, "sort": "name"}))?;
        let winonly = everything
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == "winonly")
            .unwrap();
        assert_eq!(winonly["compatible"], false);
        assert!(winonly["published_at"].as_u64().unwrap() == 400);

        let error = search(serde_json::json!({"sort": "sideways"})).unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "invalid_input");
        Ok(())
    }

    #[test]
    fn only_trusted_uses_the_daemons_trust_list() -> Result<()> {
        let dir = tempdir()?;
        let (alice, _) = browse_catalogue(dir.path())?;
        let mut config = Config::default();
        config.trust.publishers = vec![alice.public_key().to_hex()];
        let state = Arc::new(DaemonState::with_config_path(
            config,
            DaemonRole::User,
            None,
        ));
        let mut trusted = names(&call_daemon(
            &state,
            "Search",
            serde_json::json!({"store": dir.path(), "include_untrusted": true, "only_trusted": true}),
        )?);
        trusted.sort();
        assert_eq!(trusted, ["apple", "zebra"]);

        // With nobody trusted yet, "only trusted" shows nothing rather than everything.
        let empty = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ));
        assert!(names(&call_daemon(
            &empty,
            "Search",
            serde_json::json!({"store": dir.path(), "include_untrusted": true, "only_trusted": true}),
        )?)
        .is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn connecting_with_no_relays_added_does_not_wait() {
        let started = Instant::now();
        connect_with_timeout(&Client::default()).await.unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn an_empty_download_never_replaces_a_real_catalogue() -> Result<()> {
        let dir = tempdir()?;
        let empty = Catalogue {
            created_at: 1,
            releases: vec![],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        // Nothing to lose yet: an empty first catalogue is saved.
        save_refreshed_catalogue(dir.path(), &empty)?;
        assert!(load_catalogue(dir.path())?.is_some());

        let secret = "11".repeat(32);
        let real = Catalogue {
            created_at: 2,
            releases: vec![sample_release_event(&secret, "hello", "1.0.0")?],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        save_refreshed_catalogue(dir.path(), &real)?;
        let error = save_refreshed_catalogue(dir.path(), &empty).unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "relay_unreachable");
        let kept = load_catalogue(dir.path())?.unwrap();
        assert_eq!(kept.releases.len(), 1, "the real catalogue is untouched");
        assert_eq!(kept.created_at, 2);

        // A catalogue that still has releases replaces it as usual.
        let newer = Catalogue {
            created_at: 3,
            releases: vec![sample_release_event(&secret, "hello", "2.0.0")?],
            revocations: vec![],
            nip82_events: Vec::new(),
            nsite_events: Vec::new(),
        };
        save_refreshed_catalogue(dir.path(), &newer)?;
        assert_eq!(load_catalogue(dir.path())?.unwrap().created_at, 3);
        Ok(())
    }

    #[test]
    fn a_refresh_keeps_releases_the_relays_no_longer_return() -> Result<()> {
        let dir = tempdir()?;
        let secret = "11".repeat(32);
        let old = sample_release_event(&secret, "hello", "1.0.0")?;
        let new = sample_release_event(&secret, "hello", "2.0.0")?;
        save_refreshed_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 1,
                releases: vec![old.clone()],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        // The relays now only return the newer release (and repeat nothing).
        save_refreshed_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 2,
                releases: vec![new.clone(), old.clone()],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let kept = load_catalogue(dir.path())?.unwrap();
        assert_eq!(kept.created_at, 2);
        assert_eq!(kept.releases.len(), 2, "no duplicate of the repeated event");
        save_refreshed_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 3,
                releases: vec![new.clone()],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let ids: Vec<_> = load_catalogue(dir.path())?
            .unwrap()
            .releases
            .iter()
            .map(|event| event.id)
            .collect();
        assert!(ids.contains(&old.id) && ids.contains(&new.id));
        Ok(())
    }

    /// A packed `.npk` with an embedded description, for the local-file calls.
    fn local_npk(dir: &Path, name: &str, post_install: Vec<PostInstallAction>) -> Result<PathBuf> {
        let source = dir.join(format!("{name}-src"));
        fs::create_dir_all(source.join(".npack"))?;
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin").join(name), b"#!/bin/sh\n")?;
        let mut manifest = sample_manifest_with_app(AppMetadata {
            summary: Some("A local package".into()),
            ..AppMetadata::default()
        });
        manifest.name = name.into();
        manifest.version = "1.0.0".into();
        manifest.post_install = post_install;
        fs::write(
            source.join(".npack/manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let archive = dir.join(format!("{name}.npk"));
        pack_npk(&source, &archive)?;
        Ok(archive)
    }

    #[test]
    fn a_dropped_package_is_described_before_anything_is_installed() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let store = dir.path().join("store");
        let npk = local_npk(
            dir.path(),
            "hello",
            vec![PostInstallAction {
                action: "register-service".into(),
                path: "lib/systemd/user/hello.service".into(),
            }],
        )?;
        let preview = call_daemon(
            &state,
            "InspectLocal",
            serde_json::json!({"path": npk, "store": store}),
        )?;
        assert_eq!(preview["name"], "hello");
        assert_eq!(preview["version"], "1.0.0");
        assert_eq!(preview["signed"], false, "a file carries no signature");
        assert_eq!(preview["file_name"], "hello.npk");
        assert_eq!(preview["app"]["summary"], "A local package");
        assert_eq!(
            preview["post_install"][0],
            "register-service lib/systemd/user/hello.service"
        );
        assert_eq!(preview["required_capabilities"][0], "service-manager");
        assert_eq!(preview["sha256"], hash_file(&npk)?);
        assert!(preview["blocked_by"].is_null());
        // Inspecting installs nothing.
        assert!(installed_packages(Some(&store))?.is_empty());
        Ok(())
    }

    #[test]
    fn a_local_script_action_is_previewed_with_its_capability() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let store = dir.path().join("store");
        let npk = local_npk(
            dir.path(),
            "scripted",
            vec![PostInstallAction {
                action: "run-script".into(),
                path: "bin/scripted".into(),
            }],
        )?;
        let preview = call_daemon(
            &state,
            "InspectLocal",
            serde_json::json!({"path": npk, "store": store}),
        )?;
        assert_eq!(preview["post_install"][0], "run-script bin/scripted");
        assert_eq!(preview["required_capabilities"][0], "post-install-script");
        assert!(installed_packages(Some(&store))?.is_empty());
        Ok(())
    }

    #[test]
    fn bad_local_files_are_refused_with_clear_codes() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let inspect =
            |path: &Path| call_daemon(&state, "InspectLocal", serde_json::json!({"path": path}));
        // Not a .npk by name.
        let text = dir.path().join("notes.txt");
        fs::write(&text, "x")?;
        let error = inspect(&text).unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "not_a_package");
        // A .npk with no embedded description.
        let source = dir.path().join("src");
        fs::create_dir_all(source.join("bin"))?;
        fs::write(source.join("bin/x"), "x")?;
        let bare = dir.path().join("bare.npk");
        pack_npk(&source, &bare)?;
        let error = inspect(&bare).unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "not_a_package");
        // Not even an archive.
        let junk = dir.path().join("junk.npk");
        fs::write(&junk, "not an archive")?;
        assert!(inspect(&junk).is_err());
        // Missing, relative and directory paths.
        assert!(inspect(&dir.path().join("gone.npk")).is_err());
        assert!(inspect(Path::new("relative.npk")).is_err());
        let folder = dir.path().join("folder.npk");
        fs::create_dir_all(&folder)?;
        assert!(inspect(&folder).is_err());
        Ok(())
    }

    #[test]
    fn a_local_package_installs_into_the_store_and_a_service_needs_approval() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let store = dir.path().join("store");
        let npk = local_npk(dir.path(), "hello", vec![])?;
        let installed = call_daemon(
            &state,
            "InstallLocal",
            serde_json::json!({"path": npk, "store": store}),
        )?;
        assert_eq!(installed["name"], "hello");
        let listed = installed_packages(Some(&store))?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "hello");

        // A package that adds a service is refused until it is approved.
        let service = local_npk(
            dir.path(),
            "svc",
            vec![PostInstallAction {
                action: "register-service".into(),
                path: "lib/systemd/user/svc.service".into(),
            }],
        )?;
        let refused = call_daemon(
            &state,
            "InstallLocal",
            serde_json::json!({"path": service, "store": store}),
        );
        assert!(refused.is_err());
        assert_eq!(
            installed_packages(Some(&store))?.len(),
            1,
            "nothing was added"
        );
        Ok(())
    }

    #[test]
    fn installing_a_file_is_only_offered_by_the_per_user_service() -> Result<()> {
        let dir = tempdir()?;
        let system = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::System,
            None,
        ));
        let npk = local_npk(dir.path(), "hello", vec![])?;
        for method in ["InspectLocal", "InstallLocal"] {
            let error = call_daemon(&system, method, serde_json::json!({"path": npk})).unwrap_err();
            assert_eq!(
                daemon_error_code(&error.to_string()),
                "unsupported_here",
                "{method}"
            );
        }
        assert_eq!(
            polkit_action_for_method("InstallLocal"),
            Some("io.npack.install")
        );
        Ok(())
    }

    #[test]
    fn catalogue_ages_are_described_in_plain_words() {
        assert_eq!(human_age(0), "under a minute");
        assert_eq!(human_age(59), "under a minute");
        assert_eq!(human_age(60), "1 minute");
        assert_eq!(human_age(150), "2 minutes");
        assert_eq!(human_age(3600), "1 hour");
        assert_eq!(human_age(3 * 3600 + 5), "3 hours");
        assert_eq!(human_age(86_400), "1 day");
        assert_eq!(human_age(5 * 86_400), "5 days");
    }

    fn user_state() -> Arc<DaemonState> {
        Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ))
    }

    #[test]
    fn catalogue_status_reports_missing_fresh_and_stale_catalogues() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let status =
            |dir: &Path| call_daemon(&state, "CatalogueStatus", serde_json::json!({"store": dir}));
        let missing = status(dir.path())?;
        assert_eq!(missing["present"], false);
        assert_eq!(missing["stale"], false);

        let now = unix_now();
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: now - 60,
                releases: vec![],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let fresh = status(dir.path())?;
        assert_eq!(fresh["present"], true);
        assert_eq!(fresh["stale"], false);
        assert!(fresh["age_seconds"].as_u64().unwrap() >= 60);
        assert_eq!(fresh["stale_after_seconds"], CATALOGUE_STALE_SECS);

        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: now - CATALOGUE_STALE_SECS - 1,
                releases: vec![],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        assert_eq!(status(dir.path())?["stale"], true);
        Ok(())
    }

    #[test]
    fn refreshing_needs_relays_and_skips_a_catalogue_that_was_just_fetched() -> Result<()> {
        let dir = tempdir()?;
        let state = user_state();
        let refresh = |relays: Vec<&str>| {
            call_daemon(
                &state,
                "RefreshCatalogue",
                serde_json::json!({"store": dir.path(), "relay": relays}),
            )
        };
        // No relays: a clear error, and nothing is written.
        let error = refresh(vec![]).unwrap_err();
        assert_eq!(daemon_error_code(&error.to_string()), "no_relays");
        assert!(load_catalogue(dir.path())?.is_none());

        // A catalogue fetched a moment ago is returned as it is, without
        // touching the (unreachable) relay.
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: unix_now(),
                releases: vec![],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let status = refresh(vec!["ws://127.0.0.1:1"])?;
        assert_eq!(status["present"], true);
        assert_eq!(status["stale"], false);
        Ok(())
    }

    #[test]
    fn list_categories_counts_distinct_packages_most_populous_first() -> Result<()> {
        let dir = tempdir()?;
        browse_catalogue(dir.path())?;
        let state = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ));
        let categories = call_daemon(
            &state,
            "ListCategories",
            serde_json::json!({"store": dir.path(), "include_untrusted": true, "host_only": true}),
        )?;
        let pairs: Vec<(String, u64)> = categories
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["category"].as_str().unwrap().to_owned(),
                    c["count"].as_u64().unwrap(),
                )
            })
            .collect();
        // Utility: zebra + apple (winonly is another OS). Games: zebra + mango.
        assert_eq!(
            pairs,
            [
                ("Games".to_owned(), 2),
                ("Utility".to_owned(), 2),
                // One package in the catalogue lists no category.
                ("Uncategorised".to_owned(), 1)
            ]
        );
        let last = categories.as_array().unwrap().last().unwrap();
        assert_eq!(last["uncategorised"], true);
        Ok(())
    }

    #[test]
    fn browsing_without_a_catalogue_has_its_own_error_code() {
        let dir = tempdir().unwrap();
        let state = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ));
        for method in ["Search", "ListCategories"] {
            let error =
                call_daemon(&state, method, serde_json::json!({"store": dir.path()})).unwrap_err();
            assert_eq!(
                daemon_error_code(&error.to_string()),
                "no_catalogue",
                "{method}: {error}"
            );
        }
    }

    #[test]
    fn category_counts_ignore_releases_without_a_listing() {
        let result = |name: &str, categories: &[&str]| SearchResult {
            release_event_id: String::new(),
            publisher: "p".into(),
            name: name.into(),
            version: "1.0.0".into(),
            sha256: String::new(),
            content: String::new(),
            platforms: vec![],
            kind: None,
            fork_of: None,
            app: (!categories.is_empty()).then(|| AppListing {
                categories: categories.iter().map(|c| (*c).to_owned()).collect(),
                ..AppListing::default()
            }),
            published_at: 0,
            compatible: true,
            details: None,
            provides: vec![],
        };
        let counts = category_counts(&[
            result("a", &["Tools"]),
            result("a", &["Tools"]),
            result("b", &[]),
            result("c", &["tools", "Web"]),
        ]);
        assert_eq!(
            counts,
            [("Tools".to_owned(), 2), ("Web".to_owned(), 1)],
            "same package twice counts once"
        );
        // A tie between spellings is broken the same way whatever the order.
        let tie_a = category_counts(&[result("a", &["utility"]), result("b", &["Utility"])]);
        let tie_b = category_counts(&[result("b", &["Utility"]), result("a", &["utility"])]);
        assert_eq!(tie_a, [("Utility".to_owned(), 2)]);
        assert_eq!(tie_a, tie_b);
    }

    fn levels(findings: &[Finding]) -> Vec<(Level, &'static str)> {
        findings.iter().map(|f| (f.level, f.area)).collect()
    }

    #[test]
    fn doctor_reads_the_config_without_creating_it() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("npack/config.toml");
        let (findings, config) = doctor_config(Some(&path));
        assert!(
            findings
                .iter()
                .any(|f| f.level == Level::Info && f.title.contains("No config file yet"))
        );
        assert!(
            config.first_run && !config.network.relays.is_empty(),
            "defaults still apply"
        );
        assert!(!path.exists(), "a diagnosis must not create the file");

        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(
            &path,
            format!("[trust]\npublishers = [\"{TEST_PUBKEY_HEX}\"]\n"),
        )?;
        let (findings, _) = doctor_config(Some(&path));
        assert_eq!(
            levels(&findings),
            [
                (Level::Ok, "Config"),
                (Level::Info, "Config"),
                (Level::Info, "Config"),
                (Level::Ok, "Trust")
            ]
        );
        assert!(!doctor_has_failures(&findings));
        Ok(())
    }

    #[test]
    fn doctor_fails_on_a_broken_config_and_leaves_it_alone() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("config.toml");
        fs::write(&path, "[trust\nbroken")?;
        let (findings, config) = doctor_config(Some(&path));
        assert!(doctor_has_failures(&findings));
        assert!(findings[0].fix.as_deref().unwrap().contains("Fix the TOML"));
        assert!(
            !config.network.relays.is_empty(),
            "later checks still get usable settings"
        );
        assert_eq!(fs::read_to_string(&path)?, "[trust\nbroken");

        fs::write(
            &path,
            "[trust]\npublishers = [\"not-a-key\", \"also-bad\"]\n",
        )?;
        let (findings, _) = doctor_config(Some(&path));
        let trust = findings.iter().find(|f| f.area == "Trust").unwrap();
        assert_eq!(trust.level, Level::Fail);
        assert!(trust.title.starts_with("2 trusted publisher entries"));
        assert!(trust.detail.as_deref().unwrap().contains("not-a-key"));
        Ok(())
    }

    #[test]
    fn doctor_store_handles_a_store_that_does_not_exist_yet() {
        let dir = tempdir().unwrap();
        let findings = doctor_store(&dir.path().join("nope"));
        assert_eq!(levels(&findings), [(Level::Info, "Store")]);
        assert!(
            !dir.path().join("nope").exists(),
            "it must not create the store"
        );
    }

    #[test]
    fn doctor_store_calls_a_healthy_install_healthy_and_cleans_up_after_itself() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        let before: Vec<_> = fs::read_dir(&root)?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        let findings = doctor_store(&root);
        assert!(
            findings.iter().all(|f| f.level <= Level::Info),
            "{findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.title.contains("1 installed package(s) are intact"))
        );
        let after: Vec<_> = fs::read_dir(&root)?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            before.len(),
            after.len(),
            "the writability probe file is removed"
        );
        Ok(())
    }

    #[test]
    fn doctor_store_reports_a_stale_lock_without_clearing_it() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        fs::create_dir_all(&root)?;
        // A pid that cannot be running.
        fs::write(store_lock_path(&root), (u32::MAX - 1).to_string())?;
        let findings = doctor_store(&root);
        let stale = findings
            .iter()
            .find(|f| f.title.contains("interrupted"))
            .expect("stale lock noted");
        assert_eq!(stale.level, Level::Warn);
        assert!(
            store_lock_path(&root).exists(),
            "recovery is the next install's job, not the doctor's"
        );

        fs::write(store_lock_path(&root), std::process::id().to_string())?;
        let findings = doctor_store(&root);
        assert!(
            findings
                .iter()
                .any(|f| f.level == Level::Info && f.title.contains("is running"))
        );
        Ok(())
    }

    #[test]
    fn doctor_store_fails_on_a_damaged_package_list_and_does_not_touch_it() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        fs::create_dir_all(&root)?;
        fs::write(root.join("installed.json"), "{ not json")?;
        let findings = doctor_store(&root);
        assert!(
            findings
                .iter()
                .any(|f| f.level == Level::Fail && f.area == "Packages")
        );
        assert_eq!(
            fs::read_to_string(root.join("installed.json"))?,
            "{ not json"
        );
        Ok(())
    }

    #[test]
    fn doctor_lists_every_installed_problem_not_just_the_first() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("a.npk");
        fs::write(&archive, b"changed")?;
        let package = |name: &str, archive: PathBuf, files: Vec<PathBuf>| InstalledPackage {
            publisher: "p".into(),
            name: name.into(),
            version: "1.0.0".into(),
            sha256: "00".repeat(32),
            artifact: archive,
            format: default_format(),
            app_id: None,
            dependencies: vec![],
            conflicts: vec![],
            files,
            runtime_requires: vec![],
            provides: vec![],
        };
        let findings = doctor_installed(&[
            package("tampered", archive, vec![]),
            package(
                "gone",
                dir.path().join("missing.npk"),
                vec![dir.path().join("no-such-file")],
            ),
        ]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].level, Level::Warn);
        assert!(
            findings[0]
                .title
                .starts_with("3 installed package problem(s)")
        );
        let detail = findings[0].detail.as_deref().unwrap();
        assert!(detail.contains("tampered") && detail.contains("no longer matches"));
        assert!(
            detail.contains("gone")
                && detail.contains("archive is missing")
                && detail.contains("1 installed file(s)")
        );
        assert!(doctor_installed(&[]).iter().all(|f| f.level == Level::Info));
        Ok(())
    }

    #[test]
    fn doctor_catalogue_reports_age_and_absence() -> Result<()> {
        let dir = tempdir()?;
        assert_eq!(
            levels(&doctor_catalogue(dir.path(), 1_000)),
            [(Level::Info, "Catalogue")]
        );
        save_catalogue(
            dir.path(),
            &Catalogue {
                created_at: 1_000,
                releases: vec![],
                revocations: vec![],
                nip82_events: Vec::new(),
                nsite_events: Vec::new(),
            },
        )?;
        let fresh = doctor_catalogue(dir.path(), 1_000 + 86_400);
        assert_eq!(fresh[0].level, Level::Ok);
        assert!(fresh[0].title.contains("1 day(s) old"));
        let stale = doctor_catalogue(dir.path(), 1_000 + 10 * 86_400);
        assert_eq!(stale[0].level, Level::Warn);
        assert!(stale[0].fix.as_deref().unwrap().contains("npack refresh"));
        fs::write(catalogue_path(dir.path()), "garbage")?;
        assert_eq!(doctor_catalogue(dir.path(), 5)[0].level, Level::Warn);
        Ok(())
    }

    #[test]
    fn doctor_finds_tools_by_looking_not_running() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir()?;
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin)?;
        fs::write(bin.join("notify-send"), "#!/bin/sh\ntouch RAN\n")?;
        fs::set_permissions(bin.join("notify-send"), fs::Permissions::from_mode(0o755))?;
        fs::write(bin.join("pkcheck"), "not executable")?;
        fs::set_permissions(bin.join("pkcheck"), fs::Permissions::from_mode(0o644))?;
        let path = format!("{}:/nonexistent", bin.display());
        assert!(find_in_path("notify-send", &path).is_some());
        assert!(
            find_in_path("pkcheck", &path).is_none(),
            "a non-executable file isn't a tool"
        );
        assert!(find_in_path("missing", &path).is_none());

        let findings = doctor_tools(&path, Some(dir.path()));
        assert_eq!(findings[0].level, Level::Ok);
        assert!(findings[1].title.contains("isn't installed"));
        assert!(findings[2].title.contains("isn't set up"));
        assert!(
            !bin.join("RAN").exists() && !dir.path().join("RAN").exists(),
            "the tool must not be executed"
        );
        assert!(
            findings.iter().all(|f| f.level <= Level::Info),
            "missing helpers are never a failure"
        );

        let timer = dir.path().join(".config/systemd/user");
        fs::create_dir_all(&timer)?;
        fs::write(timer.join("npack-update-check.timer"), "")?;
        assert_eq!(doctor_tools(&path, Some(dir.path()))[2].level, Level::Ok);
        Ok(())
    }

    #[test]
    fn doctor_tells_a_missing_service_from_a_running_or_outdated_one() -> Result<()> {
        use std::io::{BufRead, BufReader, Write};
        let dir = tempdir()?;
        let socket = dir.path().join("npackd.sock");
        assert_eq!(
            doctor_daemon("user", &socket).level,
            Level::Info,
            "optional, so not a problem"
        );

        let serve = |name: &str, reply: &'static str| -> Result<PathBuf> {
            let path = dir.path().join(format!("{name}.sock"));
            let listener = std::os::unix::net::UnixListener::bind(&path)?;
            std::thread::spawn(move || {
                if let Ok((stream, _)) = listener.accept() {
                    let mut line = String::new();
                    let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                    let mut stream = stream;
                    let _ = stream.write_all(reply.as_bytes());
                }
            });
            Ok(path)
        };
        let running = serve("running", "{\"id\":1,\"result\":{}}\n")?;
        assert_eq!(doctor_daemon("user", &running).level, Level::Ok);
        let outdated = serve(
            "outdated",
            "{\"id\":1,\"error\":\"unknown method GetConfig\",\"error_code\":\"unknown_method\"}\n",
        )?;
        let finding = doctor_daemon("user", &outdated);
        assert_eq!(finding.level, Level::Warn);
        assert!(finding.title.contains("older than this npack"));
        let garbled = serve("garbled", "what\n")?;
        assert_eq!(doctor_daemon("user", &garbled).level, Level::Warn);
        Ok(())
    }

    #[tokio::test]
    async fn doctor_network_distinguishes_one_dead_server_from_none_working() {
        let wait = std::time::Duration::from_secs(1);
        let up = serve_http_once(http_ok("{}")).await;
        assert_eq!(doctor_blossom(&up, wait).await.level, Level::Ok);
        let down = "http://127.0.0.1:1";
        assert_eq!(doctor_blossom(down, wait).await.level, Level::Warn);
        assert_eq!(
            doctor_relay("ws://127.0.0.1:1", wait).await.level,
            Level::Warn
        );

        let findings = doctor_network(&["ws://127.0.0.1:1".into()], &[down.into()], wait).await;
        assert!(
            doctor_has_failures(&findings),
            "no working relay stops npack working"
        );
        let downloads: Vec<_> = findings.iter().filter(|f| f.area == "Downloads").collect();
        assert!(
            downloads.iter().all(|f| f.level == Level::Warn),
            "no working download server only warns"
        );
        assert!(
            downloads
                .iter()
                .any(|f| f.title.contains("No download server is reachable"))
        );

        // With no relays configured there is nothing to fail on.
        let none = doctor_network(&[], &[down.into()], wait).await;
        assert!(!doctor_has_failures(&none));
    }

    #[test]
    fn the_report_groups_by_area_shows_fixes_and_summarises() {
        let findings = vec![
            Finding::new(Level::Ok, "Config", "Config file is valid"),
            Finding::new(Level::Warn, "Store", "Something off")
                .detail("line one\nline two")
                .fix("Do the thing."),
            Finding::new(Level::Ok, "Config", "Second config note"),
        ];
        let report = render_doctor_report(&findings);
        let config_at = report.find("\nConfig\n").unwrap();
        let store_at = report.find("\nStore\n").unwrap();
        assert!(config_at < store_at);
        assert!(
            report[config_at..store_at].contains("Second config note"),
            "same-area findings are together"
        );
        assert!(report.contains("      line one\n      line two\n"));
        assert!(report.contains("→ Do the thing."));
        assert!(report.contains("1 warning(s) to look at."));

        assert!(render_doctor_report(&findings[..1]).contains("Everything looks good."));
        let failing = [Finding::new(Level::Fail, "Relays", "down")];
        assert!(render_doctor_report(&failing).contains("1 problem(s) stop npack working."));
        let both = [
            Finding::new(Level::Fail, "Relays", "down"),
            Finding::new(Level::Warn, "Store", "hmm"),
        ];
        assert!(render_doctor_report(&both).contains("plus 1 warning(s)."));
    }

    #[test]
    fn json_findings_use_lowercase_levels_and_omit_empty_fields() {
        let value = serde_json::to_value([
            Finding::new(Level::Fail, "Relays", "down").fix("Check the network."),
            Finding::new(Level::Ok, "Config", "fine"),
        ])
        .unwrap();
        assert_eq!(value[0]["level"], "fail");
        assert_eq!(value[0]["fix"], "Check the network.");
        assert!(value[0].get("detail").is_none() && value[1].get("fix").is_none());
        assert_eq!(value[1]["level"], "ok");
    }

    fn offline_plan(dir: &Path) -> DoctorPlan {
        DoctorPlan {
            config_path: Some(dir.join("config/npack/config.toml")),
            package_root: dir.join("store"),
            catalogue_root: dir.join("store"),
            offline: true,
            probe_service: false,
            path_env: String::new(),
            home: Some(dir.to_path_buf()),
            wait: std::time::Duration::from_secs(1),
        }
    }

    #[tokio::test]
    async fn doctor_findings_cover_every_area_in_report_order() {
        let dir = tempdir().unwrap();
        let findings = doctor_findings(offline_plan(dir.path())).await;
        let mut areas: Vec<&str> = Vec::new();
        for finding in &findings {
            if !areas.contains(&finding.area) {
                areas.push(finding.area);
            }
        }
        assert_eq!(
            areas,
            [
                "Config",
                "Trust",
                "Store",
                "Catalogue",
                "Service",
                "Tools",
                "Network"
            ]
        );
        assert!(!doctor_has_failures(&findings));
        // A service never asks itself whether it is running.
        assert!(
            findings
                .iter()
                .any(|f| f.title == "This service is running")
        );
        assert!(!findings.iter().any(|f| f.title.contains("isn't running")));
    }

    fn doctor_state(dir: &Path) -> Arc<DaemonState> {
        Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            Some(dir.join("config/npack/config.toml")),
        ))
    }

    #[tokio::test]
    async fn run_doctor_returns_structured_findings_and_a_healthy_flag() -> Result<()> {
        let dir = tempdir()?;
        let state = doctor_state(dir.path());
        let params = serde_json::json!({"offline": true, "store": dir.path().join("store")});
        let request = |params: serde_json::Value| DaemonRequest {
            id: 1,
            method: "RunDoctor".into(),
            params,
        };
        let reply = dispatch_daemon_request(&state, request(params.clone()), None).await?;
        assert_eq!(reply["healthy"], true);
        let findings = reply["findings"].as_array().unwrap();
        assert!(
            findings
                .iter()
                .any(|f| f["area"] == "Config" && f["level"] == "info")
        );
        assert!(findings.iter().all(|f| f["title"].is_string()));

        // A broken config is reported as a failure, after the cache has lapsed.
        *state.doctor_cache.lock().unwrap() = None;
        let config_path = dir.path().join("config/npack/config.toml");
        fs::create_dir_all(config_path.parent().unwrap())?;
        fs::write(&config_path, "[trust\nbroken")?;
        let reply = dispatch_daemon_request(&state, request(params), None).await?;
        assert_eq!(reply["healthy"], false);
        assert!(
            reply["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["level"] == "fail")
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_doctor_reuses_a_fresh_result_but_not_a_stale_one() -> Result<()> {
        let dir = tempdir()?;
        let state = doctor_state(dir.path());
        let params = serde_json::json!({"offline": true, "store": dir.path().join("store")});
        let key = (true, true, Some(dir.path().join("store")));
        let planted = vec![Finding::new(Level::Warn, "Planted", "from the cache")];
        let ask = || {
            dispatch_daemon_request(
                &state,
                DaemonRequest {
                    id: 1,
                    method: "RunDoctor".into(),
                    params: params.clone(),
                },
                None,
            )
        };

        *state.doctor_cache.lock().unwrap() =
            Some((std::time::Instant::now(), key.clone(), planted.clone()));
        let reply = ask().await?;
        assert_eq!(
            reply["findings"][0]["title"], "from the cache",
            "a burst shares one result"
        );

        let long_ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(DOCTOR_CACHE_SECS + 5))
            .unwrap();
        *state.doctor_cache.lock().unwrap() = Some((long_ago, key, planted.clone()));
        let reply = ask().await?;
        assert_ne!(
            reply["findings"][0]["title"], "from the cache",
            "an old result is not reused"
        );

        // A different request (here: not offline) never gets another's result.
        let other = (false, true, None);
        *state.doctor_cache.lock().unwrap() = Some((std::time::Instant::now(), other, planted));
        let reply = ask().await?;
        assert_ne!(reply["findings"][0]["title"], "from the cache");
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_doctor_requests_are_serialised_and_agree() -> Result<()> {
        let dir = tempdir()?;
        let state = doctor_state(dir.path());
        let params = serde_json::json!({"offline": true, "store": dir.path().join("store")});
        let ask = || {
            dispatch_daemon_request(
                &state,
                DaemonRequest {
                    id: 1,
                    method: "RunDoctor".into(),
                    params: params.clone(),
                },
                None,
            )
        };
        let (a, b, c) = tokio::join!(ask(), ask(), ask());
        let (a, b, c) = (a?, b?, c?);
        assert_eq!(a, b);
        assert_eq!(b, c, "later callers get the first run's result");
        Ok(())
    }

    #[test]
    fn run_doctor_is_read_only_so_it_is_not_gated_on_the_system_daemon() {
        assert_eq!(
            required_authorization(DaemonRole::System, 1000, "RunDoctor"),
            None
        );
    }

    #[test]
    fn the_user_daemon_serves_the_users_own_prefix_by_default() {
        let user = DaemonState::with_config_path(Config::default(), DaemonRole::User, None);
        assert!(
            user.config().install.user,
            "a normal user cannot write the system store"
        );
        let system = DaemonState::with_config_path(Config::default(), DaemonRole::System, None);
        assert!(
            !system.config().install.user,
            "the system daemon keeps the system store"
        );
        // Without an explicit store, user mode picks the per-user state directory.
        assert_eq!(install_paths(None, true).0, default_store());
    }

    #[test]
    fn list_installed_adds_an_npub_next_to_the_hex_publisher() -> Result<()> {
        let dir = tempdir()?;
        let root = dir.path().join("store");
        let keys = Keys::generate();
        install_test_version(dir.path(), &root, &keys, "1.0.0")?;
        let state = Arc::new(DaemonState::with_config_path(
            Config::default(),
            DaemonRole::User,
            None,
        ));
        let listed = call_daemon(&state, "ListInstalled", serde_json::json!({"store": root}))?;
        let item = &listed[0];
        assert_eq!(item["publisher"], keys.public_key().to_hex());
        assert_eq!(item["npub"], display_publisher(&keys.public_key().to_hex()));
        assert!(item["npub"].as_str().unwrap().starts_with("npub1"));
        Ok(())
    }

    #[test]
    fn install_staged_appimage_creates_wrapper_and_desktop_entry_for_nixos_and_standard()
    -> Result<()> {
        let dir = tempdir()?;
        let prefix = dir.path().join("prefix");
        let artifact = dir.path().join("org.example.App.AppImage");
        fs::write(&artifact, b"ELF-appimage-bytes")?;
        let manifest = Manifest {
            publisher: Keys::generate().public_key().to_hex(),
            name: "org.example.App".into(),
            version: "1.0.0".into(),
            artifact: artifact.clone(),
            sha256: "a".repeat(64),
            dependencies: Vec::new(),
            conflicts: Vec::new(),
            artifact_event: None,
            repo: None,
            commit: None,
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "appimage".into(),
            platforms: Vec::new(),
            kind: None,
            fork_of: None,
            runtime_requires: Vec::new(),
            provides: Vec::new(),
            post_install: Vec::new(),
            app: AppMetadata {
                summary: Some("Example AppImage".into()),
                categories: vec!["Utility".into()],
                ..AppMetadata::default()
            },
        };

        let runner = Path::new("/run/current-system/sw/bin/appimage-run");
        let files = install_staged_appimage(&artifact, &prefix, &manifest, Some(runner))?;
        assert_eq!(files.len(), 3);
        let wrapper = fs::read_to_string(prefix.join("bin/app"))?;
        assert!(wrapper.contains("appimage-run"));
        assert!(wrapper.contains("org.example.App.AppImage"));
        let desktop =
            fs::read_to_string(prefix.join("share/applications/org.example.App.desktop"))?;
        assert!(desktop.contains("Type=Application"));
        assert!(desktop.contains("Categories=Utility;"));

        let prefix_std = dir.path().join("prefix-std");
        install_staged_appimage(&artifact, &prefix_std, &manifest, None)?;
        let wrapper_std = fs::read_to_string(prefix_std.join("bin/app"))?;
        assert!(!wrapper_std.contains("appimage-run"));
        assert!(wrapper_std.contains("org.example.App.AppImage"));
        Ok(())
    }

    #[test]
    fn doctor_tools_reports_flatpak_and_nixos_appimage_run() -> Result<()> {
        let dir = tempdir()?;
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin)?;
        for tool in ["flatpak", "nixos-version", "appimage-run"] {
            let p = bin.join(tool);
            fs::write(&p, "#!/bin/sh\n")?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
        }
        let findings = doctor_tools(&bin.to_string_lossy(), None);
        assert!(
            findings
                .iter()
                .any(|f| f.title.contains("Flatpak is available") && f.level == Level::Ok)
        );
        assert!(
            findings
                .iter()
                .any(|f| f.title.contains("NixOS detected with appimage-run")
                    && f.level == Level::Ok)
        );
        Ok(())
    }

    #[test]
    fn install_staged_nsite_copies_files_and_manifest_to_prefix() -> Result<()> {
        let dir = tempdir()?;
        let staging_files = dir.path().join("nsite-files");
        fs::create_dir_all(staging_files.join("assets"))?;
        fs::write(staging_files.join("index.html"), b"<html>hi</html>")?;
        fs::write(staging_files.join("assets/app.js"), b"console.log(1);")?;
        let artifact = dir.path().join("site.nsite.json");
        fs::write(&artifact, b"{}")?;

        let prefix = dir.path().join("prefix");
        let files = install_staged_nsite(&staging_files, &artifact, &prefix, "my-nsite")?;
        assert_eq!(files.len(), 3);
        assert!(
            prefix
                .join("share/npack/nsites/my-nsite/index.html")
                .exists()
        );
        assert!(
            prefix
                .join("share/npack/nsites/my-nsite/assets/app.js")
                .exists()
        );
        assert!(
            prefix
                .join("share/npack/nsites/my-nsite/.nsite-manifest.json")
                .exists()
        );
        Ok(())
    }
}
