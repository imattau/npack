# Omamobile app store on npack

**Scope:** npack as Omamobile's application store, using npack's own
distribution (Nostr metadata + Blossom artifacts) and installer, with the
base system left to pacman.
**Date:** 2026-11-30
**Omamobile snapshot:** `cc1c168`
**npack snapshot:** `a79ee27` (plus the post-install actions in this worktree)

---

## 1. The model

Omamobile's base system stays pacman: Arch Linux ARM, Omarchy, the kernel,
boot images, modem stack, fingerprint and the shell. npack runs beside it as
an **application store**:

- apps are published as signed `kind:9900` release events with `.npk`
  artifacts (Blossom or an existing `--artifact-url`);
- npack installs them per user under `~/.local`, with no root and no polkit;
- pacman never sees them, and npack never touches pacman's files.

This is deliberately not a pacman front-end. `.install` scripts, libalpm
hooks, `backup=`, epoch/pkgrel and the pacman database are pacman's business
and stay there.

```
Nostr relays (kind 9900 / 9901)        Blossom or --artifact-url
        │                                      │
        └──────────  npackd (systemd --user) ──┘
                       │  $XDG_RUNTIME_DIR/npackd.sock
                       │  newline-delimited JSON-RPC
                 QML store (Quickshell)
                       │
      ~/.local/bin, ~/.local/share/applications, ~/.local/share/icons
                       │
              Omamobile launcher / shell
```

---

## 2. Decisions

| Topic | Decision |
| --- | --- |
| Seed apps | helix, feathernotes, loupe, gnome-clocks, fragments, optional ptyxis |
| Install scope | Per-user (`~/.local`) |
| Dependencies | Hybrid: thin by default, bundle only what the rootfs lacks |
| Provenance | Build from source in the aarch64 container |
| Caches | `compile-schemas` / `update-mime-database` post-install actions in npack |
| Store UI | Native QML (Quickshell), speaking npackd's RPC |
| Trust | Curated publisher allow-list; unknown publishers need explicit approval |
| Store delivery | `.npk` from day one; npack itself via one pacman package |
| Code location | Store and packaging tooling in Omamobile's repo |

---

## 3. Seed catalogue

All six are in Arch Linux ARM `extra`; the table is from their `depends`.

| App | Toolkit | Deps beyond the host | Why |
| --- | --- | --- | --- |
| **helix** | none (TUI) | glibc, libgcc, libstdc++ | Pipeline proof with no toolkit/ABI questions |
| **feathernotes** | Qt6 | hunspell, qt6-svg | Qt6 path with an almost empty dependency set |
| **loupe** | GTK4/libadwaita | glycin, libgweather-4 | Adaptive image viewer with touch gestures |
| **gnome-clocks** | GTK4/libadwaita | geoclue, libgweather-4, gnome-desktop-4 | Small adaptive utility using GeoClue |
| **fragments** | GTK4/libadwaita | transmission-cli | App driving a helper service and file portals |
| **ptyxis** *(optional)* | GTK4/libadwaita | vte4, libportal | Adaptive terminal; the real phone-app test |

**Host closure:** Omarchy's base plus Omamobile's packages provide GTK4,
libadwaita (Nautilus, Phone, Messages), Qt6 + QML (settings, shell), `imv`,
`mpv`, PipeWire, portals and GeoClue. They do **not** provide `vte4`,
`gtksourceview5`, `gjs`, WebKitGTK or GStreamer, so those are bundle-or-skip
per app.

**Suitability:** npack has `os`/`arch` and categories, and the `platform` tag
below; the store filters on it.

**Platform filter.** Releases now carry a repeatable `platform` tag, and the
seed metadata lists `["omamobile"]`. npack parses it into
`Manifest.platforms`, signs and verifies it, returns it in
`SearchResult.platforms`, and filters with `Search { "platform": "omamobile" }`
(CLI: `npack search --platform omamobile`). The store sends that filter on
every `Search` and `ListCategories`, so packages that never claimed Omamobile
do not appear, and releases with no `platform` tags never match.

Resolution is platform-aware too: `[install].platform` (or the `platform`
field on the daemon's `Install`, `Update`, `CheckUpdates` and `GetPackage`)
makes the resolver skip releases that name another platform, while releases
with no `platform` tags stay eligible. The store sends it on those
operations as well, so a later desktop release of the same name cannot be
chosen for the phone.

---

## 4. Packaging pipeline

Per app:

```
makepkg (aarch64, source)  →  app.pkg.tar.zst
        │
        ├─ drop .PKGINFO .MTREE .BUILDINFO .INSTALL .CHANGELOG
        ├─ flatten usr/  →  bin/ share/ lib/ libexec/   (prefix layout)
        ├─ rewrite Exec= → {{prefix}}/bin/app ; templates.txt
        ├─ ELF scan → runtime_requires + bundled libraries
        ├─ .npack/manifest.json (listing, SemVer-normalised version)
        └─ npack pack → app.npk (+ publishable manifest with sha256)
```

`tools/npk-convert` implements the conversion and is architecture-agnostic:
`--pkg` takes a built Arch package, `--payload` a prepared directory. It
writes the `.npk` and a manifest with the real SHA-256 beside it, ready for
`npack publish`.

### Hybrid dependency rule

For every ELF in the payload, collect `DT_NEEDED` sonames and then:

- **host provides it** → declare in `runtime_requires`, do not bundle;
- **host lacks it** → bundle the library in `lib/` and keep it out of
  `runtime_requires` (the converter already subtracts `bundled_libraries`);
- **bundling means a toolkit** (ptyxis/vte4) → decide per app whether to
  bundle or add the package to the rootfs.

### Version normalisation

npack requires SemVer; Arch versions do not always parse. The seed metadata
carries a SemVer version (`25.7.1`, `1.4.0`, `51.2.0`) and keeps the upstream
string in the listing description. A future additive `upstream-version` tag
would make this explicit.

### Prefix templates

User installs land in `~/.local`, so payloads are prefix-relative. Files that
must name their own location list `{{prefix}}` and are named in
`.npack/templates.txt`:

- `share/applications/app.desktop`: `Exec={{prefix}}/bin/app`;
- a wrapper such as `bin/helix` that execs `{{prefix}}/lib/helix/hx`.

npack expands the placeholder at install time and keeps the stored archive
pristine, so rollback re-expands it for the right prefix.

---

## 5. npack changes (implemented in this worktree)

GTK apps need `glib-compile-schemas`; some need `update-mime-database`.
npack now has two package-local post-install actions:

| Action | Runs | Cache |
| --- | --- | --- |
| `compile-schemas` | `glib-compile-schemas <prefix>/<path>` | `gschemas.compiled` |
| `update-mime-database` | `update-mime-database <prefix>/<path>` | `mime.cache` |

They are not capability-gated (they write only under the prefix), they fail
the install and roll back if the tool is missing or exits non-zero, and the
compiled cache is treated as shared: it is restored or removed on rollback
but is **not** recorded as a package-owned file, so uninstalling one package
does not delete a cache other packages read.

Protocol docs, `docs/using-npack.md` and `AGENTS.md` are updated. Tests cover
path scoping, the real tool run (skipped when a tool is absent) and rollback.

**Follow-up:** npack has no post-remove action, so a cache can keep stale
entries after uninstall. Regenerating on removal is a small future addition.

---

## 6. QML store

- **Bridge:** `npack-rpc`, a small helper that sends one JSON request to
  `$XDG_RUNTIME_DIR/npackd.sock` and prints the response, called from QML via
  `Process`. If `Quickshell.Io.Socket` works, the helper can go.
- **Screens:** Browse (search, category chips, app grid), App page (icon,
  publisher + trust badge, summary, screenshots, size, what installing does),
  Installed, Updates, Settings/Trust, transaction progress.
- **RPC:** `Search`, `ListCategories`, `GetPackage`, `GetIcon`,
  `ListInstalled`, `Install`, `Remove`, `CheckUpdates`, `Update`,
  `GetTransaction`, `CatalogueStatus`, `RefreshCatalogue`,
  `AddTrustedPublisher`.
- **Touch:** bottom navigation, large targets, swipe-back, on-screen
  keyboard, safe-area margins. Icons arrive base64 from `GetIcon` and load as
  `data:` images.
- **Independence:** app updates are npack's own; the shell shows them
  separately from `omarchy update`.

**Implemented** in the tooling patch: `packages/omamobile-store/store/`
(root, pages, card, theme, RPC wrapper), `tools/npack-rpc`, the launcher
wrapper, desktop entry, icon and `npk/omamobile-store/`. `qmllint` is clean;
the `.npk` builds and installs per user, expands the desktop `Exec=`, and the
bundled helper answers `GetConfig` from a live daemon. It also rendered in
Omamobile's desktop harness (`phone/dev/run-desktop`) at the phone's 480×1040
logical size, showing the seeded helix card, category chips and bottom
navigation. The click/install path was not exercised: the nested compositor
lost its connection to the desktop mid-run, and pointer input needs `wlrctl`
(not installed here).

---

## 7. Trust and security

- A dedicated store publisher key signs the seed apps; the secret stays
  offline like the GPG release key.
- The store ships a curated allow-list. Unknown publishers show an
  "untrusted" badge and need explicit per-install approval (`trust_once`).
- Revoked releases (kind 9901) are refused with a reason.
- **No sandbox.** An `.npk` app runs as the user with full access. The first
  install and every app page must say so; the allow-list is the safety
  mechanism.

---

## 8. Bootstrap

1. `npack` ships in `[omamobile]` as an aarch64 pacman package with a user
   unit for `npackd` — the single pacman step.
2. The store is an `.npk` from day one: install it once with
   `npack install --user omamobile-store.npk`.
3. After that the store updates itself through npack, which validates the
   whole path.

---

## 9. Phases

| Phase | Deliverable | Exit test | Effort |
| --- | --- | --- | --- |
| 0 | `helix.npk` end-to-end | **x86_64 validated**: installs, expands `{{prefix}}`, runs, verifies, removes. aarch64 recipe ready; needs Docker/qemu or an arm64 runner. | 1–2 days |
| 1 | `npk-convert` + cache actions + feathernotes/loupe/gnome-clocks | All launch from the launcher with icons | 4–6 days |
| 2 | `npack-rpc` + QML store MVP | **Implemented**: `qmllint` clean, `.npk` builds and installs, helper talks to npackd. Touch-only install to be verified on the phone. | 2–4 weeks |
| 3 | `omamobile-store.npk` + bootstrap + self-update | Store updates itself | 2–3 days |
| 4 | Shell integration, trust UI, docs | App updates visible without `omarchy update` | ~1 week |

---

## 10. Risks

- **Host closure / ABI drift** — `runtime_requires` catches missing sonames,
  not ABI changes; build against the phone's versions.
- **Loupe/glycin** — glycin's sandboxed loader may not be in the rootfs and
  can be awkward to bundle; fall back to another adaptive viewer.
- **No sandbox** — the trust policy carries the safety weight.
- **QML scope creep** — keep the MVP to browse/install/remove/update.
- **Source builds** — six apps means real patches and toolchain work; helix
  first de-risks the pipeline.
- **aarch64 builds need Docker/qemu or a native arm64 runner** — this
  worktree's host has neither, so the aarch64 step is documented, not run.

---

## 11. Open questions

1. Publisher key custody: a new store key held by the Omamobile maintainer,
   or a community key with a signed allow-list?
2. Does the store own updates for its apps only, or also surface
   `omarchy update` in one place?
3. Which `npack` version ships in `[omamobile]`, and who rebuilds it?

---

## Appendix: evidence

- Omamobile inventory: 43 packages, 25 `.install` scripts, 4 libalpm hooks,
  19 packages with `backup=`, 332 `depends`, 275 `optdepends`; repo chain
  `[omamobile] → [omarchy] → [core] → [extra] → [alarm] → [aur]`.
- Seed dependency data: Arch Linux ARM `extra` database
  (`fl.us.mirror.archlinuxarm.org`), 2026-11-30.
- npack: `run_post_install` / `validate_post_install_actions` in
  `npack-cli/src/main.rs`; `templates.rs` for `{{prefix}}`; `npack pack`,
  `npack publish`, `npack install` for the artifact flow.
- Local validation: `tools/npk-convert` + `npk/helix/build-local.sh`
  (native build) exercise the pipeline; the aarch64 build is the same
  recipe under `tools/lib/alarm.sh`.
- Pipeline validation (x86_64, 2026-11-30): `npk/helix/build-local.sh`
  built Helix 25.07.1; `npack pack` produced
  `helix-25.7.1-linux-x86_64.npk`; `npack install --user` expanded
  `{{prefix}}` in `bin/helix` and the desktop `Exec=`; `helix --version`
  ran; `npack verify` and `npack remove` succeeded. The aarch64 step is
  blocked on Docker access on this host, not on the recipe.
