# StonyPerms Family — Agent & Maintainer Guide (`stonyperms-pumpkin`)

`stonyperms-pumpkin` is the Rust WebAssembly component adapter (`stonyperms-core`,
`stonyperms-pumpkin`) for PumpkinMC. It ships in lockstep with two sibling repositories expected
next to this checkout:

- `../stonyperms-gate` — Go 1.26 Gate proxy plugin, canonical `spec/`, canonical `web/` UI, HTTP/SSE API reference
- `../stonyperms-java` — Java 25 multi-module repo (`core`, `paper`, `fabric`, `neoforge`, `velocity`); `velocity` hosts a full Gate-compatible HTTP/SSE hub and bundles `web/`
- `../stonyperms-pumpkin` — this repository (Rust WASM component for PumpkinMC)

## Family Parity Invariant

All three repositories form one product family and MUST maintain **feature, behavioral, and
contract parity** — never add a capability, bug fix, or protocol change to one member and leave the
others silently behind:

- **Hub parity (`stonyperms-gate` ↔ `stonyperms-java` Velocity):** Both proxy hubs must implement
  the same `/v1/*` routes, status codes, error codes, auth tiers, rate limiting, `Idempotency-Key`
  semantics, `GET /v1/events` SSE frames, live-save web sessions, storage backends, and `/sp`
  commands.
- **Adapter & engine parity (`Gate`, `Velocity`, `Paper`, `Fabric`, `NeoForge`, `Pumpkin`):** All engines must
  agree on permission evaluation, wildcards, `r=` regex, contexts, expiry, inheritance weights,
  tracks, affixes/meta, and audit logging as specified in `spec/`. Platform-specific limitations
  (e.g. Bukkit permission materialization, WASM host constraints) must be documented explicitly
  rather than diverging silently.
- **Governance parity:** Keep `AGENTS.md`, `docs/updater-playbook.md`, and `scripts/check-family-parity.sh` aligned across all
  three repositories whenever shared rules or surfaces change.

## Autonomous Upstream Updates

Whenever handling `upstream-release` GitHub issues or bumping Minecraft, proxy, server, loader, or
dependency versions, **read and follow [`docs/updater-playbook.md`](docs/updater-playbook.md)
end-to-end** before editing code. It defines the intake triage rules, canonical pin map,
per-platform upgrade recipes, zero-human-testing verification pyramid (static, live headless
server, protocol bot, 25-bot concurrency/chaos, third-party interop), issue closure rules, and the
living pitfall registry (which you must update across all three repos whenever a new lesson is
discovered).

## Mandatory Cross-Repo Co-Change Matrix

Whenever you touch any shared surface, keep the sibling repositories in lockstep:

| If you change | You MUST also update | Verification |
| :--- | :--- | :--- |
| **`spec/`** (data model, evaluation rules, SQLite schema, export format, conformance vectors) | **Never edit `spec/` here independently.** Author changes in `../stonyperms-gate/spec/` first, run `./scripts/sync-spec.sh` here to mirror and regenerate `spec/SHA256SUMS`, and mirror into `../stonyperms-java/core/src/test/resources/spec/` as well. | `(cd spec && sha256sum -c SHA256SUMS)` + `cargo test --workspace --locked` + `GATE_DIR=../stonyperms-gate ./scripts/interop-check.sh --require` |
| **Bridge HTTP/SSE client (`crates/stonyperms-pumpkin/`)** | Keep wire parity with both hubs: `../stonyperms-gate/api/` and `../stonyperms-java/core/src/main/java/dev/stonyperms/core/server/`. | `cargo test --workspace --locked` + `GATE_DIR=../stonyperms-gate ./scripts/interop-check.sh --require` |
| **Pumpkin / Minecraft version pins (`Cargo.toml`, `Cargo.lock`)** | Update docs here (`README.md`, `docs/`), regenerate `docs/storefront/` (`./scripts/generate-storefronts.sh`), and keep `../stonyperms-gate/web/{app.js,wiki-data.js}` (then `../stonyperms-java/scripts/sync-web-assets.sh`) and `../stonyperms-java` aligned on what versions are supported. | `./scripts/generate-storefronts.sh --check` + `cargo test --workspace --locked` + `cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3` |
| **StoreFront descriptions (`docs/storefront/`)** | **Never hand-edit generated files in `docs/storefront/`.** Edit `scripts/generate-storefronts.sh` (or Cargo/toolchain pins) and run `./scripts/generate-storefronts.sh`. Keep `pumpkin.md` aligned with `../stonyperms-gate` and `../stonyperms-java`. | `./scripts/generate-storefronts.sh --check` and `./scripts/check-family-parity.sh` |
| **Versioned release (`vX.Y.Z`)** | Tag all three repositories together (`stonyperms-gate`, `stonyperms-java`, `stonyperms-pumpkin`). Versions derive from git tags (`build.rs` / `./scripts/git-version.sh`); `Cargo.toml` keeps placeholder `0.0.0`. | `./scripts/check-release-parity.sh --local vX.Y.Z` before pushing, `./scripts/check-release-parity.sh vX.Y.Z` after |
| **`AGENTS.md`, `docs/updater-playbook.md`, or `scripts/check-family-parity.sh`** | Update all three repositories together (`docs/updater-playbook.md` and `scripts/check-family-parity.sh` must stay byte-for-byte identical). | `./scripts/check-family-parity.sh` |

## Hard Rules

- **Never add commit trailers** (`Co-Authored-By`, `Generated by`, `Signed-off-by`, etc.) in any repository.
- **Never commit secrets or bearer tokens** or hand-edit `CHANGELOG.md`.
- **Run `shellcheck scripts/*.sh`** whenever editing shell scripts.

## Local Verification (run before pushing)

```bash
./scripts/git-version.sh
(cd spec && sha256sum -c SHA256SUMS)
./scripts/generate-storefronts.sh --check
cargo fmt --all -- --check
cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3
./scripts/check-family-parity.sh
```

When `../stonyperms-gate` and Go are available locally, also run:

```bash
GATE_DIR=../stonyperms-gate ./scripts/interop-check.sh --require
```
