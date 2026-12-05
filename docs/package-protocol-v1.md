# npack package protocol v1

This document defines the current npack wire format. It is a project
protocol using Nostr custom event kinds; it is not yet a registered NIP.

## Interoperability profile

All events use the ordinary Nostr event envelope from NIP-01. The custom
package event kinds are regular events, so relays may store and replicate
them without special package support. Event IDs and signatures are computed
by the normal Nostr serialization rules; clients must verify both before
interpreting package data.

The examples in [package-event-fixtures.md](package-event-fixtures.md) are
canonical tag-shape fixtures. Values such as keys, hashes, and event IDs must
be replaced with real values and then the complete event must be signed.

## Release events

A package release is a signed Nostr event with kind 9900 and a required
["v", "1"] tag. The event author is the package publisher.

Required singleton tags (exactly one of each):

| Tag | Meaning |
| --- | --- |
| d | name/version/arch release coordinate |
| v | Protocol version, currently 1 |
| name | Package name |
| version | SemVer package version |
| os | Target OS, or any |
| arch | Target architecture, or any |
| format | Artifact format, normally npk |
| x | Lowercase SHA-256 of the artifact |
| artifact | NIP-94 kind 1063 event ID |

The artifact event must be signed by the same publisher and contain the
same SHA-256 x tag. Its URL tags identify candidate download locations.
Clients verify the downloaded bytes against x; URLs and Blossom servers are
transport only.

`x` is exactly 64 lowercase hexadecimal characters. `version` is SemVer.
`d` is `<name>/<version>/<arch>`. The canonical artifact format for v1 is
`npk`, a tar archive compressed with zstd. Package names and tag values that
carry identifiers must not contain path traversal components.

Optional singleton tags are repo and commit, linking the release to a NIP-34
repository and source commit. When present, `repo` must be a valid
`30617:<pubkey>:<identifier>` repository address and `commit` must be a
non-empty commit identifier. Clients may use these values for provenance
display and later repository-state verification; source availability is not
required to install an otherwise valid artifact.

The optional singleton `kind` tag classifies the artifact. It is a lowercase
identifier (letters, digits, `-`). Absent, or `package`, means an ordinary
installable package. Any other value, such as `nix-recipe`, marks a
metadata-style artifact consumed by an external tool through `npack resolve`;
npack refuses to install it. Clients that do not recognise a kind must not
install the artifact.

The optional singleton `fork-of` tag, `["fork-of", "<publisher-hex>", "<name>",
"<release-event-id>"]`, records the release this one was forked from. It is
provenance only: clients may display it but must not treat it as trust, and
the referenced release need not be available.

Store-listing tags let a software centre describe a release before anything is
downloaded. They are optional, additive (older clients ignore them) and do not
change the protocol version. Singleton tags: `summary` (one line, at most 140
characters), `description` (at most 4000 characters, newlines allowed),
`homepage` (an http(s) URL), `license` (an SPDX-style expression, at most 128
characters), `release-date` (`YYYY-MM-DD`), and `["icon", "<url>", "<sha256>"]`,
a PNG or SVG of at most 256 KiB published as its own Blossom blob, with the
SHA-256 of its bytes. Repeatable tags: `category` (a whitespace-free word of at
most 32 characters; at most 8) and `screenshot` (an http(s) URL; at most 6).

Four more listing tags were added after 0.5.0, in the same additive way.
`release-notes` (at most 2000 characters, newlines allowed) is the "what's new"
for this version. `support` (an http(s) URL) is where to ask for help; clients
show it as a link the user opens and never fetch it. `download-size` and
`installed-size` are decimal byte counts, written by `npack publish` from the
file it uploads and from the regular files inside the `.npk`; a value of zero or
above 16 TiB is dropped. They are the publisher's statement, shown so a store
can say "12 MB" before downloading: the signed `x` hash, not the size, decides
whether bytes are accepted. All four are singleton tags.

A publisher can fix a listing by publishing the same release again (same
name, version, os and arch). Clients show only the newest event
(`created_at`, then event id) for each publisher, name, version, os and arch.

Publishers must stay within these limits, and `npack publish` enforces them.
Clients must treat every listing value as untrusted text from a stranger: read
leniently (clean control and bidirectional-override characters, cap length, and
drop a value that does not validate rather than rejecting the release), never
fetch or render a URL without the user's action, and verify an icon's SHA-256
before using it. A release whose listing tags are all dropped is still valid.
Duplicated singleton listing tags make the release invalid, like any other
singleton.

Repeatable tags:

| Tag | Values |
| --- | --- |
| depends | name, requirement, or publisher, name, requirement |
| conflicts | name, requirement, or publisher, name, requirement |
| requires | Runtime capability requirement |
| provides | Runtime capability supplied by the package |
| platform | Platform the release targets, a lower-case identifier such as `omamobile`; repeatable |
| post-install | action, relative-path |
| install-input | JSON-encoded install-input descriptor |
| category | Store-listing category (see above) |
| screenshot | Store-listing screenshot URL (see above) |

Singleton listing tags added after 0.5.0: `release-notes`, `support`,
`download-size`, `installed-size` (see above).

Unknown tags are ignored for forward compatibility. Required singleton tags
must not be duplicated. Malformed dependency or post-install tags invalidate
the release.

Known post-install actions are `create-directory`, `compile-schemas`,
`update-mime-database`, `register-service` and `run-script`. The first three
are package-local; `register-service` is gated by the `service-manager`
capability; `run-script` is gated by `post-install-script` and is only
permitted for user installs, where it runs as that user. A client refuses an
action it does not implement rather than silently skipping it.

Install-input descriptors are signed release metadata. Each descriptor has
`id`, a namespaced `value_type`, `required`, `sensitive`, optional
`description`, and an opaque JSON `constraints` value. The type namespace is
open; clients may define platform-specific types. Clients that cannot handle
a required type must stop before installing. Per-install values are supplied
through npackd `Install.install_values`, keyed by descriptor id. npack checks
that required values are present and rejects undeclared ids; type-specific
interpretation belongs to clients/platform integrations. Values are not
release metadata, are not persisted, and publisher-provided validators are
never executed.

## Revocation events

A revocation is a signed Nostr event with kind 9901, signed by the release
publisher, and containing:

    ["v", "1"]
    ["e", "<release-event-id>"]
    ["name", "<package-name>"]
    ["version", "<semver>"]
    ["x", "<sha256>"]
    ["reason", "<human-readable-reason>"]

The required tags occur exactly once, `e` is a 64-character event ID, `x` is
exactly 64 hexadecimal characters, `version` is SemVer, and `reason` is
non-empty. Clients treat a valid revocation referencing a release event as
authoritative and reject that release. Deleting or replacing the original
event is not required.

## Identity and trust

The event author is the publisher identity. Clients may display it as npub
but should compare keys canonically. Package names are not globally owned;
the stable identity is publisher key plus package name.

Trust lists, relay selection, NIP-65 user relay discovery, and curator
policies are client decisions. NIP-85 reputation is not an installation
security requirement in v1.

## Release keys

Delegated or offline release keys are deliberately not part of v1. Releases
are signed directly by the publisher event-author key. The proposed
authorization event is reserved as a separately versioned extension in
release-key-model.md, pending protocol review.
