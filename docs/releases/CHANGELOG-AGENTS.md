# Reformed Agent: Agent-Readable Release Changelog

- Package: `reformed-agent` (`hermes-cli` binary `reformed`, desktop binary `reformed-desktop`)
- Latest stable tag: `v0.25.2` (2026-12-17)
- Licence: MIT
- Releases: `https://github.com/yungSNAT/reformed-agent/releases`
- Verification: file assets (`.tar.gz`, `.zip`, `.deb`, `.rpm`, `.msi`, `.dmg`, `.AppImage` and `.mcpb`) carry `SHA256SUMS`, cosign 3 `.sigstore.json` bundles and `gh attestation verify` SLSA provenance, with CycloneDX SBOM attestations on CLI archives, `.deb`/`.rpm` packages and desktop installers. Container images (from `v0.24.0`) are signed by OCI digest with cosign and attested with SLSA build provenance and CycloneDX SBOM attestations (no `SHA256SUMS` or `.sigstore.json` blob bundles).
- Supported versions for security fixes: latest release and `main` (`SECURITY.md`).

> **Critical upgrade action:** If running `v0.25.1`, upgrade to `v0.25.2` before executing `reformed sessions prune` to prevent unintended snapshot deletion.

## Release Index

| Tag | Date | Commit | Key change | Upgrade action | Release notes |
| --- | --- | --- | --- | --- | --- |
| `v0.25.2` | 2026-12-17 | `1ebbb27a` | Safe `sessions prune`, backup size limits, media context budgets | Upgrade before pruning sessions | [`v0.25.2.md`](./v0.25.2.md) |
| `v0.25.1` | 2026-12-17 | `cc84674b` | Linux AppImage built on Ubuntu 24.04 (`glibc` 2.39 baseline) | Replace `v0.25.0` AppImage if `GLIBC_2.43` missing | [`v0.25.1.md`](./v0.25.1.md) |
| `v0.25.0` | 2026-12-16 | `a2d7351c` | In-process PDF/Office/ODF extraction, extra architectures, MCP resources & `.mcpb` | Check API server token, TLS key permissions, cron commands and skill/tool policy | [`v0.25.0.md`](./v0.25.0.md) |
| `v0.24.0` | 2026-12-15 | `6d95853e` | First container image (`ghcr.io`), Windows `--attach-gateway`, bounded subagent results | Review provider key/endpoint bindings, TTS gateway mode and Photon Node.js version | [`v0.24.0.md`](./v0.24.0.md) |
| `v0.23.1` | 2026-12-13 | `0b4dceff` | Static Visual C++ runtime on Windows desktop MSI | Upgrade `v0.23.0` Windows desktop in place | [`v0.23.1.md`](./v0.23.1.md) |
| `v0.23.0` | 2026-12-13 | `eadd9f10` | First desktop installers (MSI, DMG, AppImage); prevents duplicate scheduled runs | Use matching desktop/CLI builds; read `v0.22.0` migration guide if upgrading from `v0.22.0` | Tag only (no file in `docs/releases/`) |
| `v0.22.0` | 2026-11-24 | `3e3e09d4` | Earlier baseline release with checksummed, cosign-signed archives (`hermes-ultra` naming) | Stop legacy gateway and set `HERMES_HOME` before moving to `v0.23.0+` | Tag only (no file in `docs/releases/`) |

## v0.25.2 (2026-12-17)

- status: `stable` (latest)
- commit: `1ebbb27a` (tag object `aff756cc`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.1...v0.25.2`
- notes: `docs/releases/v0.25.2.md`
- upgrade_action: Upgrade from `v0.25.1` before running `reformed sessions prune`; verify `reformed --version`.
- fixed:
  - `sessions prune 365` and `sessions prune --older-than 365` now enforce the same cutoff; rejects blank sources, conflicting ages, invalid day counts, session ID flags and export options before deleting files.
  - Keeps snapshots linked to sessions with no recorded end time (including named copies) when `state.db` is present, and aborts if selection changes during confirmation.
  - Backup restoration enforces per-file and total archive size limits (`#1255`).
  - Context budgets account for media and keep tool calls paired with their results (`#1308`).
  - Prevents a late save from overwriting a cancelled continuation (`#1301`).

## v0.25.1 (2026-12-17)

- status: `superseded` (upgrade to `v0.25.2` for `sessions prune` fix)
- commit: `cc84674b` (tag object `bbecca74`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.0...v0.25.1`
- notes: `docs/releases/v0.25.1.md`
- upgrade_action: Replace the `v0.25.0` Linux AppImage if it reports missing `GLIBC_2.43`.
- fixed:
  - Desktop AppImage and bundled engine now build on Ubuntu 24.04 (`#1319`); release CI rejects binaries requiring newer than `glibc` 2.39.
  - Opening a session skips an unnecessary search index read when the insert trigger is intact, and includes SQLite's extended error code on failure (`#1310`).
  - Valid namespace mounts outside the profile no longer block uninstall on Linux (`#1313`).

## v0.25.0 (2026-12-16)

- status: `superseded`
- commit: `a2d7351c` (tag object `567c74a0`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.24.0...v0.25.0`
- notes: `docs/releases/v0.25.0.md`
- upgrade_action:
  - Non-loopback API server requires `platforms.api_server.token` (or `auth_token`) between 32 and 512 bytes with no embedded ASCII whitespace or control characters (`#1254`). Explicit loopback tokens are also capped at 512 bytes.
  - TLS private key must be a regular PEM file of at most 64 KiB (owner-only on Unix, e.g. `0600`, `#1254`).
  - Remove scheduled commands that stop or restart their own gateway (`#1138`).
  - Verify configured skill guard and tool policy before startup; CLI now honours them at startup (`#1203`, `#1223`).
- added:
  - In-process `read_file` extraction on local backend for PDF, EPUB, `.ipynb`, `.docx`, `.docm`, `.xlsx`, `.xlsm`, `.pptx`, `.pptm`, `.ppsx`, `.ppsm`, `.odt`, `.odp` and `.ods` (`#1165`).
  - Linux static musl archives for `aarch64`, `armv7` hard float, `i686` and `riscv64`; Windows archives for `aarch64` and `i686` (`#1149`).
  - Linux container adds `arm/v7`, `386` and `riscv64` alongside `amd64` and `arm64` (`#1239`).
  - `reformed gateway migrate --multiplex --dry-run` (`--json` supported, `#1166`).
  - MCP resource and prompt tools (`#1215`), read/write/external tool annotations on `reformed mcp serve` (`#1129`) and `reformed-agent.mcpb` package for Linux and macOS (`x86_64`, `arm64`, `#1283`).
  - `/approvals`, `/autoprune status`, `/battery on` and `/refine` commands (`#1169`).
  - Closest-match hints on failed patches (`#1202`), full OAuth URL handling on Windows (`#1171`), desktop machine info and file listing (`#1259`), Rust `1.100.1` build support documented.
- library:
  - Session store records per-request token counts and prompt cache usage (`#1213`).
  - Managed skill promotion archives and restores verified revisions under policy checks (`#1211`).

## v0.24.0 (2026-12-15)

- status: `superseded`
- commit: `6d95853e` (tag object `3b068ec9`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.1...v0.24.0`
- notes: `docs/releases/v0.24.0.md`
- upgrade_action:
  - Saved provider keys no longer follow changed endpoints, commands, arguments or provider names (`reformed config set` requires removing or replacing the old credential first).
  - `tts` with `use_gateway: true` no longer falls back to direct OpenAI or ElevenLabs keys.
  - Photon sidecar requires Node.js `20.19+` (20.x) or `22.12+` (Node.js 18 and 21 dropped).
  - Windows `--attach-gateway` requires matching `reformed.exe` and `reformed-desktop.exe` from `v0.24.0` or later.
- added:
  - First Linux container image: `ghcr.io/yungsnat/reformed-agent:0.24.0` (`amd64` and `arm64`, Debian 13 slim, user `10000`, `/data`, cosign + SLSA provenance + CycloneDX SBOM).
  - Windows desktop `--attach-gateway` support via named pipe restricted to same user, sign-in session, elevation and integrity level; `reformed gateway ensure|status|stop|restart` on Windows; turn persistence across window close/reopen.
  - Subagent result budgets sharing half of parent remaining context (2,000 to 24,000 characters per result; full text archived owner-only under `cache/pruned`).
  - Profile-edit locking to prevent lost concurrent updates.
- fixed:
  - Scrubbed environment and 60-second limit for ffmpeg video-frame extraction; partial-clone `GIT_NO_LAZY_FETCH` probe for git `2.43.0`; named-profile bot relay roster path; Windows skill flush confinement; linked-worktree build revision handling; SQLite WAL truncation; Photon sidecar `protobufjs` and `css-what` updates.
- library:
  - `hermes-core::reasoning_recovery` and `hermes-provider-runtime::routing_policy` added (not yet wired into agent).

## v0.23.1 (2026-12-13)

- status: `superseded`
- commit: `0b4dceff` (tag object `63321a72`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.0...v0.23.1`
- notes: `docs/releases/v0.23.1.md`
- upgrade_action: Upgrade Windows `v0.23.0` desktop in place with `reformed-desktop-windows-x86_64.msi`.
- fixed:
  - Windows desktop app and bundled engine link the Visual C++ runtime statically, resolving missing `VCRUNTIME140.dll` startup failures.

## v0.23.0 (2026-12-13)

- status: `superseded`
- commit: `eadd9f10` (tag object `d7ff3b5b`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.22.0...v0.23.0`
- notes: No standalone file in `docs/releases/`; facts verified from git history and `README.md`.
- upgrade_action: If upgrading from `v0.22.0`, stop any legacy `hermes-ultra` gateway, set `HERMES_HOME` to keep the existing profile and review `README.md#upgrading-an-existing-install`. Rust callers: `CronJob`, `TaskResult` and `AggregateMetrics` gained new fields (`README.md#upgrading-an-existing-install`).
- added:
  - First desktop installers (Windows `x86_64` MSI, Apple silicon DMG, Linux `x86_64` AppImage).
  - Duplicate scheduled run prevention and evaluation, context and gateway behaviour fixes (`#1114`).

## v0.22.0 (2026-11-24)

- status: `legacy`
- commit: `3e3e09d4` (tag object `dfea4f58`)
- notes: No standalone file in `docs/releases/`; facts verified from git history and `README.md`.
- details:
  - Checksummed, cosign-signed release archives for Linux `x86_64`/`aarch64`/musl, macOS `x86_64`/`aarch64` and Windows `x86_64` (published under earlier `hermes-agent-ultra` / `hermes-ultra` naming with default home `~/.hermes-agent-ultra`, prior to `.deb`/`.rpm` packages and cosign 3 signing).
