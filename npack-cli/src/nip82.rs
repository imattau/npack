use nostr_sdk::prelude::*;
use semver::Version;
use std::collections::HashMap;

pub const APP_KIND: u16 = 32267;
pub const RELEASE_KIND: u16 = 30063;
pub const ASSET_KIND: u16 = 3063;
pub const DELETION_KIND: u16 = 5;

pub const FLATPAK_MIME: &str = "application/vnd.flatpak";
pub const APPIMAGE_MIMES: &[&str] = &[
    "application/vnd.appimage",
    "application/x-appimage",
    "application/x-iso9660-appimage",
];

/// A verified NIP-82 software asset (32267 app + 30063 release + 3063 asset)
/// signed by a single publisher and matched to a host os/arch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nip82ResolvedAsset {
    pub app_event: Event,
    pub release_event: Event,
    pub asset_event: Event,
    pub publisher: String,
    pub identifier: String,
    pub display_name: Option<String>,
    pub version: String,
    pub format: String,
    pub os: String,
    pub arch: String,
    pub sha256: String,
    pub urls: Vec<String>,
    pub size: Option<u64>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub icon_url: Option<String>,
    pub screenshots: Vec<String>,
    pub categories: Vec<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub release_notes: Option<String>,
}

fn tag_value<'a>(event: &'a Event, name: &str) -> Option<&'a str> {
    event
        .tags
        .iter()
        .find(|tag| tag.as_slice().first().map(String::as_str) == Some(name))
        .and_then(|tag| tag.as_slice().get(1).map(String::as_str))
}

fn tag_values<'a>(event: &'a Event, name: &str) -> Vec<&'a str> {
    event
        .tags
        .iter()
        .filter(|tag| tag.as_slice().first().map(String::as_str) == Some(name))
        .filter_map(|tag| tag.as_slice().get(1).map(String::as_str))
        .filter(|value| !value.is_empty())
        .collect()
}

/// Maps a NIP-82 `f` platform identifier (e.g. `linux-x86_64`) to `(os, arch)`.
pub fn platform_to_os_arch(platform: &str) -> Option<(&'static str, &'static str)> {
    match platform.trim().to_ascii_lowercase().as_str() {
        "linux-x86_64" | "linux-amd64" => Some(("linux", "x86_64")),
        "linux-aarch64" | "linux-arm64" => Some(("linux", "aarch64")),
        "linux-x86" | "linux-i686" | "linux-i386" => Some(("linux", "x86")),
        "macos-aarch64" | "darwin-aarch64" | "macos-arm64" | "darwin-arm64" => {
            Some(("macos", "aarch64"))
        }
        "macos-x86_64" | "darwin-x86_64" | "macos-amd64" | "darwin-amd64" => {
            Some(("macos", "x86_64"))
        }
        "windows-x86_64" | "windows-amd64" => Some(("windows", "x86_64")),
        "windows-aarch64" | "windows-arm64" => Some(("windows", "aarch64")),
        _ => None,
    }
}

/// Maps `(os, arch)` to the canonical NIP-82 `f` platform tag.
pub fn os_arch_to_platform(os: &str, arch: &str) -> Option<String> {
    match (os, arch) {
        ("linux", "x86_64") => Some("linux-x86_64".into()),
        ("linux", "aarch64") => Some("linux-aarch64".into()),
        ("linux", "x86") => Some("linux-x86".into()),
        ("macos", "aarch64") => Some("darwin-arm64".into()),
        ("macos", "x86_64") => Some("darwin-x86_64".into()),
        ("windows", "x86_64") => Some("windows-x86_64".into()),
        _ => None,
    }
}

/// Maps a NIP-82 `m` MIME type to an npack package format (`flatpak` or `appimage`).
pub fn mime_to_format(mime: &str) -> Option<&'static str> {
    let lower = mime.trim().to_ascii_lowercase();
    if lower == FLATPAK_MIME {
        Some("flatpak")
    } else if APPIMAGE_MIMES.contains(&lower.as_str()) {
        Some("appimage")
    } else {
        None
    }
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Parses a version string into SemVer, tolerating a leading `v` (e.g. `v1.2.3`)
/// or two-part `1.2` -> `1.2.0`.
pub fn parse_lenient_semver(raw: &str) -> Option<Version> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if let Ok(v) = Version::parse(trimmed) {
        return Some(v);
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() == 2
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
    {
        return Version::parse(&format!("{}.{}.0", parts[0], parts[1])).ok();
    }
    None
}

fn asset_matches_target(
    asset: &Event,
    target_os: &str,
    target_arch: &str,
) -> Option<(String, String)> {
    let platforms = tag_values(asset, "f");
    if platforms.is_empty() {
        return Some((target_os.to_owned(), target_arch.to_owned()));
    }
    for f in platforms {
        if let Some((os, arch)) = platform_to_os_arch(f)
            && (target_os == "any" || os == target_os)
            && (target_arch == "any" || arch == target_arch)
        {
            return Some((os.to_owned(), arch.to_owned()));
        }
    }
    None
}

/// Resolves verified NIP-82 `(32267, 30063, 3063)` tuples from a mixed slice
/// of Nostr events, applying signature verification, NIP-09 `kind: 5` deletions,
/// same-author trust, and `target_os`/`target_arch` filtering.
///
/// For each `(publisher, identifier, format)` combination, only the newest
/// non-deleted release's matching asset is returned.
pub fn resolve_nip82_events(
    events: &[Event],
    target_os: &str,
    target_arch: &str,
    trusted_publishers: &[String],
) -> Vec<Nip82ResolvedAsset> {
    let mut deleted_coords: HashMap<String, u64> = HashMap::new();
    let mut deleted_ids: HashMap<String, (String, u64)> = HashMap::new();

    let mut apps: HashMap<(String, String), Event> = HashMap::new();
    let mut releases_by_coord: HashMap<(String, String), Vec<Event>> = HashMap::new();
    let mut assets_by_id: HashMap<String, Event> = HashMap::new();

    for event in events {
        if event.verify().is_err() {
            continue;
        }
        let pubkey = event.pubkey.to_hex();
        match event.kind.as_u16() {
            DELETION_KIND => {
                let ts = event.created_at.as_secs();
                for a in tag_values(event, "a") {
                    if a.split(':').nth(1) == Some(pubkey.as_str()) {
                        deleted_coords
                            .entry(a.to_owned())
                            .and_modify(|prev| *prev = (*prev).max(ts))
                            .or_insert(ts);
                    }
                }
                for e in tag_values(event, "e") {
                    deleted_ids
                        .entry(e.to_owned())
                        .and_modify(|(_, prev)| *prev = (*prev).max(ts))
                        .or_insert((pubkey.clone(), ts));
                }
            }
            APP_KIND => {
                if !trusted_publishers.is_empty()
                    && !trusted_publishers.iter().any(|p| p == &pubkey)
                {
                    continue;
                }
                let Some(d) = tag_value(event, "d").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let key = (pubkey, d.to_owned());
                apps.entry(key)
                    .and_modify(|existing| {
                        if event.created_at > existing.created_at
                            || (event.created_at == existing.created_at && event.id > existing.id)
                        {
                            *existing = event.clone();
                        }
                    })
                    .or_insert_with(|| event.clone());
            }
            RELEASE_KIND => {
                if !trusted_publishers.is_empty()
                    && !trusted_publishers.iter().any(|p| p == &pubkey)
                {
                    continue;
                }
                // Channel tag `c`: if present, keep `main` (default release channel).
                if let Some(channel) = tag_value(event, "c")
                    && channel != "main"
                {
                    continue;
                }
                let Some(a) = tag_value(event, "a") else {
                    continue;
                };
                if a.split(':').nth(1) != Some(pubkey.as_str()) {
                    continue;
                }
                releases_by_coord
                    .entry((pubkey, a.to_owned()))
                    .or_default()
                    .push(event.clone());
            }
            ASSET_KIND => {
                if !trusted_publishers.is_empty()
                    && !trusted_publishers.iter().any(|p| p == &pubkey)
                {
                    continue;
                }
                assets_by_id.insert(event.id.to_hex(), event.clone());
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    for ((pubkey, identifier), app_event) in apps {
        let coord = format!("{APP_KIND}:{pubkey}:{identifier}");
        if deleted_coords
            .get(&coord)
            .is_some_and(|&del_ts| del_ts >= app_event.created_at.as_secs())
        {
            continue;
        }
        if deleted_ids
            .get(&app_event.id.to_hex())
            .is_some_and(|(del_pk, _)| del_pk == &pubkey)
        {
            continue;
        }
        let Some(mut rels) = releases_by_coord.remove(&(pubkey.clone(), coord.clone())) else {
            continue;
        };
        rels.retain(|r| {
            !deleted_ids
                .get(&r.id.to_hex())
                .is_some_and(|(del_pk, _)| del_pk == &pubkey)
        });
        rels.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });

        let Some(release_event) = rels.into_iter().next() else {
            continue;
        };

        let release_version = tag_value(&release_event, "version")
            .or_else(|| {
                tag_value(&release_event, "d").and_then(|d| d.rsplit_once('@').map(|(_, v)| v))
            })
            .map(str::to_owned);

        let mut seen_formats = Vec::new();
        for asset_id in tag_values(&release_event, "e") {
            let Some(asset_event) = assets_by_id.get(asset_id) else {
                continue;
            };
            if asset_event.pubkey != app_event.pubkey {
                continue;
            }
            let Some(mime) = tag_value(asset_event, "m") else {
                continue;
            };
            let Some(format) = mime_to_format(mime) else {
                continue;
            };
            if seen_formats.contains(&format) {
                continue;
            }
            let Some(sha256) = tag_value(asset_event, "x")
                .map(str::to_ascii_lowercase)
                .filter(|s| is_valid_sha256_hex(s))
            else {
                continue;
            };
            let urls: Vec<String> = tag_values(asset_event, "url")
                .into_iter()
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned)
                .collect();
            if urls.is_empty() {
                continue;
            }
            let Some((os, arch)) = asset_matches_target(asset_event, target_os, target_arch) else {
                continue;
            };
            let Some(version_raw) = release_version
                .clone()
                .or_else(|| tag_value(asset_event, "version").map(str::to_owned))
            else {
                continue;
            };
            let Some(semver) = parse_lenient_semver(&version_raw) else {
                continue;
            };

            let size = tag_value(asset_event, "size").and_then(|s| s.parse::<u64>().ok());
            let display_name = tag_value(&app_event, "name").map(str::to_owned);
            let summary = tag_value(&app_event, "summary").map(str::to_owned);
            let description = if app_event.content.trim().is_empty() {
                None
            } else {
                Some(app_event.content.trim().to_owned())
            };
            let icon_url = tag_value(&app_event, "icon")
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned);
            let screenshots = tag_values(&app_event, "image")
                .into_iter()
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned)
                .collect();
            let categories = tag_values(&app_event, "t")
                .into_iter()
                .map(str::to_owned)
                .collect();
            let license = tag_value(&app_event, "license").map(str::to_owned);
            let homepage = tag_value(&app_event, "url")
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned);
            let repository = tag_value(&app_event, "repository")
                .filter(|u| is_safe_http_url(u))
                .map(str::to_owned);
            let release_notes = if release_event.content.trim().is_empty() {
                None
            } else {
                Some(release_event.content.trim().to_owned())
            };

            seen_formats.push(format);
            out.push(Nip82ResolvedAsset {
                app_event: app_event.clone(),
                release_event: release_event.clone(),
                asset_event: asset_event.clone(),
                publisher: pubkey.clone(),
                identifier: identifier.clone(),
                display_name,
                version: semver.to_string(),
                format: format.to_owned(),
                os,
                arch,
                sha256,
                urls,
                size,
                summary,
                description,
                icon_url,
                screenshots,
                categories,
                license,
                homepage,
                repository,
                release_notes,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_event(keys: &Keys, kind: u16, content: &str, tags: Vec<Vec<String>>) -> Event {
        let parsed_tags: Vec<Tag> = tags
            .into_iter()
            .map(|t| Tag::parse(&t).expect("valid tag"))
            .collect();
        EventBuilder::new(Kind::Custom(kind), content)
            .tags(parsed_tags)
            .finalize(keys)
            .expect("sign event")
    }

    #[test]
    fn resolves_valid_nip82_flatpak_and_appimage_assets() {
        let keys = Keys::generate();
        let pubkey = keys.public_key().to_hex();
        let sha_fp = "a".repeat(64);
        let sha_ai = "b".repeat(64);

        let asset_fp = signed_event(
            &keys,
            ASSET_KIND,
            "",
            vec![
                vec!["x".into(), sha_fp.clone()],
                vec!["m".into(), FLATPAK_MIME.into()],
                vec!["f".into(), "linux-x86_64".into()],
                vec!["url".into(), "https://cdn.example.com/app.flatpak".into()],
                vec!["size".into(), "1048576".into()],
            ],
        );
        let asset_ai = signed_event(
            &keys,
            ASSET_KIND,
            "",
            vec![
                vec!["x".into(), sha_ai.clone()],
                vec!["m".into(), "application/vnd.appimage".into()],
                vec!["f".into(), "linux-x86_64".into()],
                vec!["url".into(), "https://cdn.example.com/app.AppImage".into()],
            ],
        );
        let release = signed_event(
            &keys,
            RELEASE_KIND,
            "Bug fixes",
            vec![
                vec!["a".into(), format!("32267:{pubkey}:org.example.App")],
                vec!["d".into(), "org.example.App@1.2.3".into()],
                vec!["version".into(), "1.2.3".into()],
                vec!["c".into(), "main".into()],
                vec!["e".into(), asset_fp.id.to_hex()],
                vec!["e".into(), asset_ai.id.to_hex()],
            ],
        );
        let app = signed_event(
            &keys,
            APP_KIND,
            "Full description",
            vec![
                vec!["d".into(), "org.example.App".into()],
                vec!["name".into(), "Example App".into()],
                vec!["summary".into(), "A test app".into()],
                vec!["f".into(), "linux-x86_64".into()],
                vec!["t".into(), "utilities".into()],
            ],
        );

        let resolved =
            resolve_nip82_events(&[app, release, asset_fp, asset_ai], "linux", "x86_64", &[]);
        assert_eq!(resolved.len(), 2);
        assert!(
            resolved
                .iter()
                .any(|r| r.format == "flatpak" && r.sha256 == sha_fp)
        );
        assert!(
            resolved
                .iter()
                .any(|r| r.format == "appimage" && r.sha256 == sha_ai)
        );
        assert_eq!(resolved[0].version, "1.2.3");
        assert_eq!(resolved[0].display_name.as_deref(), Some("Example App"));
    }

    #[test]
    fn rejects_cross_author_release_or_asset_and_respects_deletions() {
        let author = Keys::generate();
        let attacker = Keys::generate();
        let author_pk = author.public_key().to_hex();
        let sha = "c".repeat(64);

        let attacker_asset = signed_event(
            &attacker,
            ASSET_KIND,
            "",
            vec![
                vec!["x".into(), sha.clone()],
                vec!["m".into(), FLATPAK_MIME.into()],
                vec!["f".into(), "linux-x86_64".into()],
                vec!["url".into(), "https://evil.example.com/app.flatpak".into()],
            ],
        );
        let author_release = signed_event(
            &author,
            RELEASE_KIND,
            "",
            vec![
                vec!["a".into(), format!("32267:{author_pk}:org.example.App")],
                vec!["version".into(), "1.0.0".into()],
                vec!["e".into(), attacker_asset.id.to_hex()],
            ],
        );
        let app = signed_event(
            &author,
            APP_KIND,
            "",
            vec![vec!["d".into(), "org.example.App".into()]],
        );

        let resolved = resolve_nip82_events(
            &[app.clone(), author_release, attacker_asset],
            "linux",
            "x86_64",
            &[],
        );
        assert!(resolved.is_empty(), "cross-author asset must be rejected");

        // Now test NIP-09 deletion of the app
        let asset_ok = signed_event(
            &author,
            ASSET_KIND,
            "",
            vec![
                vec!["x".into(), sha],
                vec!["m".into(), FLATPAK_MIME.into()],
                vec!["f".into(), "linux-x86_64".into()],
                vec!["url".into(), "https://cdn.example.com/app.flatpak".into()],
            ],
        );
        let release_ok = signed_event(
            &author,
            RELEASE_KIND,
            "",
            vec![
                vec!["a".into(), format!("32267:{author_pk}:org.example.App")],
                vec!["version".into(), "1.0.0".into()],
                vec!["e".into(), asset_ok.id.to_hex()],
            ],
        );
        let deletion = signed_event(
            &author,
            DELETION_KIND,
            "",
            vec![vec![
                "a".into(),
                format!("32267:{author_pk}:org.example.App"),
            ]],
        );
        let resolved_after_delete = resolve_nip82_events(
            &[app, release_ok, asset_ok, deletion],
            "linux",
            "x86_64",
            &[],
        );
        assert!(resolved_after_delete.is_empty());
    }
}
