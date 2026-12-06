use nostr_sdk::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub const ROOT_KIND: u16 = 15128;
pub const NAMED_KIND: u16 = 35128;
pub const DELETION_KIND: u16 = 5;

const B36_CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const B36_PUBKEY_LEN: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsiteFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsiteResolvedSite {
    pub event: Event,
    pub publisher: String,
    pub dtag: Option<String>,
    pub host: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub files: Vec<NsiteFile>,
    pub servers: Vec<String>,
    pub created_at: u64,
    pub manifest_sha256: String,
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

pub fn is_valid_dtag(dtag: &str) -> bool {
    !dtag.is_empty()
        && dtag.len() <= 63
        && !dtag.ends_with('-')
        && dtag
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Encodes a 32-byte public key as NIP-5A's 50-character lowercase base36 label.
pub fn pubkey_to_base36(pubkey: &PublicKey) -> String {
    let bytes = pubkey.to_bytes();
    let mut digits = [0u8; B36_PUBKEY_LEN];
    // Big-endian base-256 to base-36 conversion in fixed buffer
    let mut buf = bytes.to_vec();
    for out in digits.iter_mut().rev() {
        let mut rem: u16 = 0;
        for b in &mut buf {
            let acc = (rem << 8) | u16::from(*b);
            *b = (acc / 36) as u8;
            rem = acc % 36;
        }
        *out = B36_CHARS[rem as usize];
    }
    String::from_utf8(digits.to_vec()).expect("ascii base36")
}

/// Canonical NIP-5A host: `npub1...` for root sites (15128), `<pubkeyB36><dtag>` for named sites (35128).
pub fn canonical_host(pubkey: &PublicKey, dtag: Option<&str>) -> String {
    match dtag {
        Some(d) => format!("{}{d}", pubkey_to_base36(pubkey)),
        None => pubkey.to_bech32().unwrap_or_else(|_| pubkey.to_hex()),
    }
}

fn is_safe_nsite_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\0') && !path.split('/').any(|seg| seg == "..")
}

fn parse_nsite_files(event: &Event) -> Vec<NsiteFile> {
    let mut files = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) != Some("path") {
            continue;
        }
        let Some(path) = slice.get(1).map(String::as_str) else {
            continue;
        };
        let Some(sha) = slice.get(2).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if is_safe_nsite_path(path) && is_valid_sha256_hex(&sha) {
            files.push(NsiteFile {
                path: path.to_owned(),
                sha256: sha,
            });
        }
    }
    files
}

fn compute_manifest_sha256(files: &[NsiteFile]) -> String {
    let mut sorted: Vec<(&str, &str)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    sorted.sort();
    let mut hasher = Sha256::new();
    for (p, h) in sorted {
        hasher.update(p.as_bytes());
        hasher.update(b":");
        hasher.update(h.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

/// Resolves verified NIP-5A nsite manifests (kinds 35128 and 15128) from a slice
/// of Nostr events, applying signature verification, NIP-09 `kind: 5` deletions,
/// and `trusted_publishers` filtering.
pub fn resolve_nsite_events(
    events: &[Event],
    trusted_publishers: &[String],
) -> Vec<NsiteResolvedSite> {
    let mut deleted_coords: HashMap<String, u64> = HashMap::new();
    let mut deleted_ids: HashMap<String, (String, u64)> = HashMap::new();
    let mut latest: HashMap<(String, u16, Option<String>), Event> = HashMap::new();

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
            NAMED_KIND => {
                if !trusted_publishers.is_empty()
                    && !trusted_publishers.iter().any(|p| p == &pubkey)
                {
                    continue;
                }
                let Some(d) = tag_value(event, "d").filter(|d| is_valid_dtag(d)) else {
                    continue;
                };
                let key = (pubkey, NAMED_KIND, Some(d.to_owned()));
                latest
                    .entry(key)
                    .and_modify(|existing| {
                        if event.created_at > existing.created_at
                            || (event.created_at == existing.created_at && event.id > existing.id)
                        {
                            *existing = event.clone();
                        }
                    })
                    .or_insert_with(|| event.clone());
            }
            ROOT_KIND => {
                if !trusted_publishers.is_empty()
                    && !trusted_publishers.iter().any(|p| p == &pubkey)
                {
                    continue;
                }
                let key = (pubkey, ROOT_KIND, None);
                latest
                    .entry(key)
                    .and_modify(|existing| {
                        if event.created_at > existing.created_at
                            || (event.created_at == existing.created_at && event.id > existing.id)
                        {
                            *existing = event.clone();
                        }
                    })
                    .or_insert_with(|| event.clone());
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    for ((pubkey, kind, dtag), event) in latest {
        if let Some(ref d) = dtag {
            let coord = format!("{kind}:{pubkey}:{d}");
            if deleted_coords
                .get(&coord)
                .is_some_and(|&del_ts| del_ts >= event.created_at.as_secs())
            {
                continue;
            }
        }
        if deleted_ids
            .get(&event.id.to_hex())
            .is_some_and(|(del_pk, _)| del_pk == &pubkey)
        {
            continue;
        }
        let files = parse_nsite_files(&event);
        if files.is_empty() {
            continue;
        }
        let manifest_sha256 = compute_manifest_sha256(&files);
        let servers = tag_values(&event, "server")
            .into_iter()
            .filter(|u| is_safe_http_url(u))
            .map(str::to_owned)
            .collect();
        let title = tag_value(&event, "title").map(str::to_owned);
        let description = tag_value(&event, "description")
            .or_else(|| tag_value(&event, "summary"))
            .map(str::to_owned);
        let host = canonical_host(&event.pubkey, dtag.as_deref());
        out.push(NsiteResolvedSite {
            created_at: event.created_at.as_secs(),
            event,
            publisher: pubkey,
            dtag,
            host,
            title,
            description,
            files,
            servers,
            manifest_sha256,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_event(keys: &Keys, kind: u16, tags: Vec<Vec<String>>) -> Event {
        let parsed_tags: Vec<Tag> = tags
            .into_iter()
            .map(|t| Tag::parse(&t).expect("valid tag"))
            .collect();
        EventBuilder::new(Kind::Custom(kind), "")
            .tags(parsed_tags)
            .finalize(keys)
            .expect("sign event")
    }

    #[test]
    fn resolves_named_and_root_nsite_events_and_respects_deletions() {
        let keys = Keys::generate();
        let pubkey = keys.public_key().to_hex();
        let sha_index = "a".repeat(64);
        let sha_js = "b".repeat(64);

        let named = signed_event(
            &keys,
            NAMED_KIND,
            vec![
                vec!["d".into(), "my-app".into()],
                vec!["title".into(), "My Nsite App".into()],
                vec!["description".into(), "A static Nostr app".into()],
                vec!["path".into(), "/index.html".into(), sha_index.clone()],
                vec!["path".into(), "/app.js".into(), sha_js],
                vec!["server".into(), "https://blossom.example.com".into()],
            ],
        );
        let root = signed_event(
            &keys,
            ROOT_KIND,
            vec![
                vec!["title".into(), "Root Site".into()],
                vec!["path".into(), "/index.html".into(), sha_index],
            ],
        );

        let resolved = resolve_nsite_events(&[named.clone(), root], &[]);
        assert_eq!(resolved.len(), 2);
        let named_res = resolved
            .iter()
            .find(|s| s.dtag.as_deref() == Some("my-app"))
            .expect("named site");
        assert_eq!(named_res.files.len(), 2);
        assert_eq!(named_res.host.len(), 50 + "my-app".len());
        assert_eq!(named_res.title.as_deref(), Some("My Nsite App"));

        let del = signed_event(
            &keys,
            DELETION_KIND,
            vec![vec!["a".into(), format!("35128:{pubkey}:my-app")]],
        );
        let after_del = resolve_nsite_events(&[named, del], &[]);
        assert!(after_del.is_empty());
    }

    #[test]
    fn rejects_unsafe_nsite_paths() {
        let keys = Keys::generate();
        let sha = "c".repeat(64);
        let bad = signed_event(
            &keys,
            NAMED_KIND,
            vec![
                vec!["d".into(), "bad-site".into()],
                vec!["path".into(), "/../etc/passwd".into(), sha],
            ],
        );
        assert!(resolve_nsite_events(&[bad], &[]).is_empty());
    }
}
