# npack store

The npack store is a static, nsite-compatible catalogue of software published
on Nostr and installable with npack. It is a reader: it does not download or
run package code, and it has no server component.

## What v1 does

- Reads signed `kind:9900` release events and `kind:9901` revocations from the
  visitor's relays, then shows the newest event per publisher, name, version,
  `os` and `arch`.
- Searches by package name, summary, description, category, dependency text
  and publisher name, and filters by category, `os`, `arch`, artifact kind,
  trusted publisher and revocation.
- Shows package pages with the store listing, every version artifact, declared
  dependencies and capabilities, post-install actions, provenance, the artifact
  event's download URLs, the signed SHA-256 and an install command to copy.
- Shows publisher pages with a NIP-05 status and the keys to compare.
- Uses Nostr login for a per-account local trust list and, through NIP-65, the
  person's read relays.

It deliberately does not install anything: there is no install button, no
artifact execution, and no browser-side package store. Installation remains in
`npack` and `npack-gui`.

## How it reads the protocol

`src/lib/npack/` is the whole data layer.

- `parse.ts` mirrors the client's v1 checks: required singleton tags, a SemVer
  version, a 64-hex artifact hash and event id, safe package names, and the
  listing tag limits. Listing text is cleaned the same way as npack's
  `clean_listing_text` (control and bidi-override characters dropped, plus
  length caps), because a listing is untrusted text from a stranger.
- `catalogue.ts` keeps the newest event per release coordinate, applies
  revocations, groups releases into packages, chooses the newest non-revoked
  version, and computes category/platform counts. A revoked release never
  becomes the "latest" while a live version exists.
- `fetch.ts` pages relay queries with `until` (relays cap a response at a few
  hundred events), then merges the download with the locally cached catalogue
  by event id. A relay that is slow or has dropped old events therefore cannot
  make software disappear from a working catalogue — the same reasoning as
  `npack refresh`'s merge.
- `cache.ts` keeps the merged catalogue in `localStorage` for instant loads.
  The five-minute freshness check and manual Refresh trigger a background
  update; **Updated …** in the UI tells you how old the shown data is.
- `demo.ts` is a clearly labelled sample catalogue for design review and for
  an empty relay set. It is never mixed with live data: a persistent banner
  says so, and `?demo=1` / `?demo=0` toggles it.

The connection pool verifies event ids and signatures before events reach this
code. The store still applies its own protocol-version and tag checks; a
signature proves authorship, not that the metadata is a valid npack release.

## Icons and NIP-05

An icon is fetched from the URL in the signed `icon` tag and its SHA-256 is
checked before the image is shown (`useVerifiedIcon`). A mismatching, oversized
or non-PNG/SVG image falls back to a generated letter tile. The fetch may use
the configured CORS proxy for servers that do not send CORS headers; the bytes
still have to hash correctly.

NIP-05 names are verified against `https://<domain>/.well-known/nostr.json`,
directly first and through the CORS proxy if the domain does not allow it. A
name that does not map back to the publisher key is shown as *claimed, not
verified*. Lists show profile names only; the package page is where the
verification happens.

## Trust

The trust list is a local client decision, exactly like `[trust].publishers` in
npack's `config.toml`. It is stored under a per-Nostr-account key in
`localStorage`, is never published, and changes nothing unless *Only trusted
publishers* or *Trusted publishers* is used. The CLI has its own list; the
Trusted publishers page says so and shows the commands.

## Routes

| Path | Page |
| --- | --- |
| `/` | Store overview, live stats, categories, recent releases, protocol summary |
| `/browse` | Catalogue with search and filters (`q`, `category`, `os`, `arch`, `kind`, `sort`, `trusted`, `revoked`) |
| `/package/:publisher/:name` | Package details, versions, requirements, provenance, install command |
| `/publisher/:npub` | Publisher profile, identity details and packages |
| `/publish` | Copyable packaging and publication commands for the current key |
| `/about` | Protocol, security model and project status |
| `/trusted` | Local trust list |
| `/:nip19` | `npub`/`nprofile` redirect to the publisher page; `nevent` resolves a release |

## Development

The store lives at the repository root and is a Vite + React + TypeScript app;
the Rust workspace is unaffected.

```bash
npm install
npm run dev       # Vite dev server
npm run build     # dist/
npm run test      # typecheck, lint and unit tests
```

`npm run build` also writes `dist/404.html`, which static hosts and nsite need
for client-side routes. `.nsite/config.json` holds the nsite site identity,
relays, Blossom servers and `index.html` fallback. `public/` contains the
favicon, app mark and the sample catalogue's icons.

## Boundaries

- Publication is not implemented here. `npack publish` signs and uploads; the
  store only reads the result. The Publish page is a guide, not a form.
- No install and no artifact execution. Screenshots are only fetched after the
  visitor asks to load them; homepage and support links are opened by the
  visitor.
- No NIP-85 reputation or curator policy. Trust is a local key list.
- The protocol is a project format, not a registered NIP.
