# GitHub Actions release pipeline

The repository includes a tag-driven reference workflow at
`.github/workflows/release.yml`. It treats GitHub Actions as a builder and
provenance source, while keeping the package protocol independent of GitHub.

For a `v<version>` tag, the workflow:

1. Builds `npack` in release mode.
2. Creates a deterministic Linux x86-64 `.npk` archive.
3. Builds an x86-64 Debian package (`.deb`) and RPM package (`.rpm`) with the
   `npack` binary and man page.
4. Inspects the built executable's ELF `DT_NEEDED` entries and writes them as
   `runtime_requires` in the package manifest.
5. Writes a package manifest and SHA-256 checksum file.
6. Generates an SPDX SBOM.
7. Creates a GitHub build-provenance attestation for the `.npk`.
8. Uploads the bundle as a GitHub Release and workflow artifact.

The native packages depend on the system C library and CA certificates. Their
package manager metadata supports routine install and removal; npack's own
`.npk` package format remains the source for Nostr-published releases.

## Cutting a release without a local push

Bump the version in both `Cargo.toml` files and `Cargo.lock`, and merge that to
the default branch. Then run the `Create release` workflow from the Actions tab
on that branch, entering the version (no `v` prefix) and a one-line summary. It
checks the version against both crates (`packaging/check-release-version.sh`),
refuses an existing tag or release, creates the annotated `v<version>` tag, and
starts `Release package` on it. The dispatch is explicit because a tag pushed
with the workflow's own token does not start other workflows.

To rehearse, run `Release package` by hand on the default branch: it builds
everything but skips the GitHub Release and the Nostr job.

To add native packages to an existing GitHub Release, run the
`Publish Linux packages` workflow from the Actions tab and enter the release
version without its `v` prefix. It checks out that release's tag and uploads
the matching `.deb` and `.rpm` files to that release. This workflow does not
publish anything to Nostr.

Set the repository variable `NOSTR_PUBLISHER` to the publisher's public key.
Configure the protected `release` environment with the secret
`NOSTR_SECRET_KEY`, containing a dedicated package-publisher private key. Add
the repository variables `NOSTR_RELAYS` and `NOSTR_BLOSSOM_SERVERS`, one URL
per line. The tag-only publish job downloads the attested bundle and invokes
`npack publish` with those values.

Each artifact event lists the package's GitHub Release asset URL
(`--artifact-url`) as its primary download location, and the Blossom servers as
mirrors. Before signing, the job downloads each asset and refuses to continue
unless it is byte-identical to the package it built. The store icon is not
uploaded to Blossom: it is served from the tagged source on
`raw.githubusercontent.com` (`--icon-url`), checked the same way.

This first implementation uses GitHub Secrets because it is the simplest
working deployment. The private key is available to the isolated release job
only; it is not exposed to pull requests or printed in logs. Use a dedicated
publisher key rather than a personal primary identity. A future NIP-46 or
OIDC-backed signer can replace this job without changing the package format.

The resulting trust claims remain separate:

- GitHub attestation: this exact artifact came from this repository/workflow
  and commit.
- Nostr signature: the publisher authorizes this package release.
- SHA-256: every Blossom, GitHub, or other transport copy has identical bytes.

The workflow is intentionally a reference implementation rather than a
protocol dependency. Other builders may produce the same `.npk`, manifest,
and event shape from GitLab, Forgejo, a local build, or a reproducible-build
service.

## Pulling from the ngit mirror

`.github/workflows/ngit-pull.yml` runs on every push to the default branch,
hourly, and on demand. The push trigger means a push to GitHub checks ngit
for unseen work right away, rather than waiting for the hourly schedule; the
schedule still catches ngit-side commits that arrive with no corresponding
GitHub push. It fetches the repository's GRASP-hosted copy at
`https://relay.ngit.dev/npub1khf5amw8mrupe649a5mhkk3d2d8wjj06urz6kwawpftk4f68tjlstdmd3q/npack.git`
and, if that has commits the default branch does not, merges them on the
`ngit-pull` branch, opens a pull request and merges it with a merge commit.
A conflicting merge fails the run without pushing anything; resolve it locally:

```bash
git fetch https://relay.ngit.dev/npub1khf5amw8mrupe649a5mhkk3d2d8wjj06urz6kwawpftk4f68tjlstdmd3q/npack.git master
git merge FETCH_HEAD
```

There is nothing to configure and no secret: the mirror is a plain git server,
so reading it needs no key and no `ngit` install. Set the repository variable
`NGIT_REPOSITORY_URL` if the repository moves. If branch protection blocks the
bot's merge, the pull request stays open for a maintainer.

The other direction stays deliberate, because publishing signed state needs a
maintainer key: with a `nostr` remote in your checkout, `git push nostr master`
sends your commits to ngit.

### Checking GitHub before a push to nostr

ngit has no server-side hook, so there's no way to run something the moment
someone pushes to it the way `ngit-pull.yml`'s `push` trigger does for
GitHub. The local equivalent is a git `pre-push` hook: enable it once per
checkout with

```bash
git config core.hooksPath githooks
```

and `githooks/pre-push` then runs before any `git push nostr <branch>`,
fetches `origin` and refuses the push if GitHub has commits that branch
doesn't have yet (telling you the fetch-and-merge command to run first). It
only touches pushes to the remote named `nostr`; every other push is
unaffected. Skip it once, having already looked, with
`NGIT_SKIP_FORGE_CHECK=1 git push nostr <branch>`.

## Pulling from GitHub, on the ngit side

`ngit-pull.yml` only ever writes to GitHub (through the repository's own
token); it never pushes anything to Nostr. The matching direction —
advancing Nostr's state when GitHub is ahead — needs a Nostr signing key
(`ngit --customize` → `nostr.signer`, an nsec or NIP-46 bunker), which
GitHub Actions does not have and should not be given. That half runs instead
as a plain script wherever the repository's signer is already configured:
`packaging/ngit-pull-from-forge.sh`, with `packaging/ngit-pull-from-forge.service`
and `.timer` to run it hourly as a systemd user unit (edit the
`WorkingDirectory` in the `.service` file to your checkout first, then
`systemctl --user enable --now ngit-pull-from-forge.timer`).

It fetches `origin` and compares with the same `git rev-list --left-right
--count` ahead/behind check `ngit-pull.yml` effectively performs, in the
other direction:

| ahead (nostr-only) | behind (GitHub-only) | Result |
| --- | --- | --- |
| 0 | 0 | In sync, no-op |
| 0 | > 0 | Clean fast-forward: fast-forward the local branch, then `ngit sync --trust-server --ref-name <branch>` |
| > 0 | 0 | GitHub isn't ahead; nothing to do here (that's `ngit-pull.yml`'s job) |
| > 0 | > 0 | **Diverged.** Exits 1 without changing anything. |

It never runs plain `ngit sync` or `ngit sync --force` to resolve a
divergence — those publish or re-publish Nostr state to git servers; they do
not reconcile two sides that have each made commits the other lacks. A real
divergence needs a human: merge or rebase, then push the result wherever it
belongs (`git push nostr +<branch>` to make Nostr match a resolved local
branch, or push to GitHub the usual way).

## Limits worth knowing

- Scheduled runs are best effort and GitHub disables them after 60 days
  without repository activity.
- Only the default branch is merged; other branches on ngit are fetched but
  not mirrored.
- `ngit-pull-from-forge.sh`/`.timer` run outside GitHub Actions and are only
  as reliable as the machine and signer they're scheduled on; nothing
  verifies they're actually running. A stopped timer just means GitHub-side
  commits stop reaching Nostr until someone runs the script or re-enables it.
