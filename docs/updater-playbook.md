# StonyPerms Family — Autonomous Updater's Playbook

> **Audience:** Autonomous coding agents and maintainers responding to `upstream-release` GitHub
> issues or requests like *"there are outdated issues, please update"*.
>
> **Goal:** Execute upstream Minecraft, proxy, server, loader, toolchain, and dependency upgrades
> across `stonyperms-gate`, `stonyperms-java`, and `stonyperms-pumpkin` with **zero regressions,
> zero manual human testing, zero broken `main` pushes, and zero cross-repo drift**.
>
> **Living Document Rule:** This playbook is canonical in `stonyperms-gate/docs/updater-playbook.md`,
> mirrored byte-for-byte into `stonyperms-java/docs/updater-playbook.md` and
> `stonyperms-pumpkin/docs/updater-playbook.md`, and enforced by `scripts/check-family-parity.sh`.
> **Whenever an upgrade uncovers a new upstream quirk, protocol change, test trick, or failure mode,
> update Section 7 of this playbook in all three repos before finishing.**

---

## 0. Definition of "Done" & Hard Integrity Invariants

An upgrade is **NOT done** when it merely compiles. It is done **only** when every applicable item
below is proven with real command output:

1. **Pins and coupled toolchain/CI files updated accurately** (never hand-editing generated files).
2. **All static, lint, unit, security, and conformance tests pass** across every touched repository.
3. **Real headless server verification passes** against the actual upgraded server/proxy runtime
   (not mocks alone), exercising real plugin loading, permission evaluation, bridge HTTP/SSE sync,
   write-back, commands, and persistence.
4. **Tier 3 concurrency, chaos, interop, and upgrade-migration/rolling-upgrade checks pass**
   whenever the upgrade touches a Minecraft line, server/loader runtime, bridge/SSE/cache layer,
   storage/config schema, or chat/permission applier.
5. **Derived surfaces are regenerated and synced**: `docs/storefront/*`, `web/` → Velocity mirror,
   `docs/limitations.md`, `README.md`, `docs/install.md`, and `scripts/check-family-parity.sh`
   exits `0`.
6. **Upstream watcher self-check passes**: `python3 scripts/check-upstream.py --dry-run` reports
   the upgraded upstream(s) as **Up to date** with zero errors.
7. **Every required GitHub Actions check is green on `main`** (routed via **Branch + PR** whenever
   any required CI check cannot run locally!) **before** closing the corresponding `upstream-release`
   issue(s) with exact commit SHAs and verification evidence.

### Non-Negotiable Anti-Cheating & Spec Integrity Invariant
- **NEVER edit `spec/` conformance fixtures, test vectors, or expected outputs** — even if you
  regenerate `spec/SHA256SUMS` to keep parity green — in order to make a breaking upstream change
  pass tests. `spec/` defines StonyPerms' behavioral contract and may ONLY change in an explicit,
  user-approved specification change.
- **NEVER delete tests, disable CI jobs, or loosen/weaken existing assertions** (or add fake stubs,
  broad `catch (Exception ignored)`, or skipped checks) to force an upstream bump green.
- **Supply-chain integrity:** Download runtime binaries and interop plugins ONLY from official
  canonical registries (Mojang `piston-meta`, PaperMC Fill v3, Fabric Meta/Maven, Quilt Meta/Maven,
  NeoForged Maven, Maven Central, Modrinth API with SHA-512 verification, crates.io, Go module proxy,
  official GitHub releases with `checksums.sha256`). Never disable TLS verification (`curl -k`) or
  bypass checksums.

---

## 1. Pre-Flight Check & Autonomous Intake Protocol

### 1.0 Pre-Flight Environment & Git Hygiene (Run BEFORE Editing Anything)
1. **Verify all three sibling checkouts exist, are clean, and are synced with `origin/main`:**
   (`.github/workflows/storefront-sync.yml` can auto-commit to `main`; always fetch/rebase first!)
   ```bash
   for repo in ../stonyperms-gate ../stonyperms-java ../stonyperms-pumpkin; do
     echo "=== $(basename "$repo") ==="
     (cd "$repo" && git status -s && git fetch origin && git status -sb)
   done
   ```
   - Abort and report if any repo has unrelated uncommitted edits.
   - Fast-forward clean checkouts (`git pull --ff-only origin main`) before starting.
2. **Audit available local toolchains & GitHub CLI auth:**
   ```bash
   for cmd in go java rustc cargo node python3 shellcheck gh; do
     printf '%-12s %s\n' "$cmd" "$(command -v "$cmd" || echo MISSING)"
   done
   java -version 2>&1 | head -n 1 || true
   rustup target list --installed 2>/dev/null | grep -F wasm32-wasip3 || echo "wasm32-wasip3: MISSING"
   gh auth status || true
   ```
   - Record which CI gates **cannot** run locally (e.g. `go` missing, `wasi-sdk` missing for Pumpkin
     SQLite WASM, no local PostgreSQL 17 / MariaDB 11 for `sql-live`).
   - **Rule:** If ANY required CI check for a touched repo cannot be run locally — OR if the update
     spans multiple repos / a new Minecraft line — you **MUST** use **Branch + PR mode** (Section 6),
     never a direct push to `main`.

- **Write the highlights before tagging:** Every versioned release (`vX.Y.Z`) MUST commit
  `docs/releases/vX.Y.Z.md` with the exact heading `` ## Highlights in `vX.Y.Z` `` and at least one
  `###` section containing a bulleted highlight (`-`, `*`, or `+` marker). `scripts/generate-release-notes.sh`
  and every Release workflow refuse to publish a versioned tag without it; commit-only notes are
  not an acceptable fallback. The rolling `nightly` channel is exempt.

### 1.1 Intake, Multi-Issue Batching & Non-Spam Blocker Policy
List all open `upstream-release` issues across all three repos:

```bash
for repo in andreisugu/stonyperms-gate andreisugu/stonyperms-java andreisugu/stonyperms-pumpkin; do
  echo "=== $repo ==="
  gh issue list -R "$repo" --label upstream-release --state open \
    --json number,title,labels,url,createdAt
done
```

Read each issue (`gh issue view <num> -R <repo> --json title,body,labels,comments`) and triage:

| Issue Type | Action Policy |
| :--- | :--- |
| **Same-MC-line full release** (Gate `vX.Y.Z`, Velocity `X.Y.Z`, Fabric Loader, Fabric API on current MC, `fabric-permissions-api`, `PlaceholderAPI`, Pumpkin host/API on current MC) | **Update immediately.** Process independently even if a newer Minecraft line issue is held. |
| **Beta → Stable graduation on current MC line** (`Paper <mc>-stable`, `NeoForge <mc>.x` without `-beta`) | **Update immediately** and remove beta caveats from `docs/limitations.md`, `scripts/generate-storefronts.sh`, and `web/`. |
| **Folia `STABLE` on current MC line** | **Verify immediately** with `./scripts/live-smoke.sh --build --chaos velocity folia`, then update Folia notes in docs/storefronts/web. |
| **Quilt Loader full release** | **Verify immediately**: inspect `quilt.mod.json` `provides.fabricloader` (printed in the issue), run `./scripts/live-smoke.sh --build --chaos velocity quilt`, update `VERIFIED_QUILT_LOADER` in `stonyperms-java/scripts/check-upstream.py`, and update docs/storefronts/web to reflect whether our pinned MC line is unblocked. |
| **New Minecraft full release** (e.g., `26.5` or `26.4.2`) | **Check full-stack readiness first.** Never bump `minecraftVersion` in isolation if core adapters (Fabric API, Paper, NeoForge, Pumpkin, Gate) have no compatible release yet. See **Section 3.9**. |

- **Mixed-batch rule:** Never let a blocked Minecraft-line issue stall unblocked same-MC updates
  (e.g. Gate, Velocity, Fabric Loader, PlaceholderAPI, Pumpkin host). Ship and close the unblocked
  updates cleanly, and leave only the genuinely blocked issue(s) open.
- **Non-spam blocker comment rule:** Before commenting on a held/blocked issue, inspect its existing
  comments (`gh issue view <num> -R <repo> --json comments`). Only post a new comment if the blocker
  state has materially changed since the last status comment.
- **Strict Prerelease Rule:** Never replace a stable pin with a prerelease (`-alpha`, `-beta`, `-rc`,
  `-SNAPSHOT`) unless intentionally moving the entire family onto a new Minecraft release whose
  server ecosystem is still in beta (and document the exact beta boundary in `docs/limitations.md`).

---

## 2. Canonical Pin, Toolchain & CI Co-Change Map

Every version in the StonyPerms family has **one source-of-truth pin** plus coupled metadata,
toolchain, and generated files. Edit sources of truth first, then run generators.

### 2.1 Platform & API Pins
| Upstream | Repo | Source-of-Truth Pin | Secondary / Metadata Files | Generated / Synced Files |
| :--- | :--- | :--- | :--- | :--- |
| **Minekube Gate** | `stonyperms-gate` | `go.mod` (`go.minekube.com/gate`) | `README.md`, `web/{app.js,wiki-data.js}` | `docs/storefront/gate.md`, Velocity `stonyperms-web/` |
| **Minecraft** | `stonyperms-java` (family-wide) | `fabric/build.gradle.kts` (`minecraftVersion`), `neoforge/build.gradle.kts` (`minecraftVersion`) | `paper/src/main/resources/plugin.yml` (`api-version`), `fabric/src/main/resources/fabric.mod.json` (`depends.minecraft`), `neoforge/src/main/resources/META-INF/neoforge.mods.toml` (auto-expanded from `minecraftVersion` + `minecraftNextMinor`), `docs/{install,limitations}.md`, `README.md`, `stonyperms-gate/web/{app.js,wiki-data.js}`, `scripts/mc2641-smoke-bot.py` (protocol & packets) | All 6 `docs/storefront/*.md`, Velocity `stonyperms-web/` |
| **Velocity** | `stonyperms-java` | `velocity/build.gradle.kts` (`velocityApiVersion`) | `docs/{install,limitations}.md`, `README.md` | `docs/storefront/velocity.md` |
| **Paper / Folia** | `stonyperms-java` | `paper/build.gradle.kts` (`paperApiVersion`) | `paper/src/main/resources/plugin.yml` (`api-version` — see Section 7.2!), `docs/{install,limitations}.md`, `scripts/generate-storefronts.sh` | `docs/storefront/paper.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` + sync |
| **Fabric Loader** | `stonyperms-java` | `fabric/build.gradle.kts` (`loaderVersion`) | `fabric/src/main/resources/fabric.mod.json` (`depends.fabricloader` — keep floor conservative for Quilt!) | `docs/storefront/fabric.md` |
| **Fabric API** | `stonyperms-java` | `fabric/build.gradle.kts` (`fabricApiVersion`) | `fabric/src/main/resources/fabric.mod.json` | `docs/storefront/fabric.md` |
| **Quilt Loader** | `stonyperms-java` | `scripts/check-upstream.py` (`VERIFIED_QUILT_LOADER`) | `docs/limitations.md`, `scripts/generate-storefronts.sh`, `stonyperms-gate/web/{app.js,wiki-data.js}` | `docs/storefront/fabric.md`, Velocity `stonyperms-web/` |
| **NeoForge** | `stonyperms-java` | `neoforge/build.gradle.kts` (`neoForgeVersion`, `net.neoforged.moddev`) | `docs/{install,limitations}.md`, `scripts/generate-storefronts.sh` | `docs/storefront/neoforge.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` + sync |
| **fabric-permissions-api** | `stonyperms-java` | `fabric/build.gradle.kts` (`me.lucko:fabric-permissions-api:<ver>`) | `fabric/src/main/resources/fabric.mod.json` (`fabric-permissions-api-v0` floor if raised) | `docs/storefront/fabric.md` |
| **PlaceholderAPI** | `stonyperms-java` | `paper/build.gradle.kts` (`placeholderApiVersion`) | `docs/integrations.md` (if API changed) | `docs/storefront/paper.md` |
| **PumpkinMC Host** | `stonyperms-pumpkin` | `scripts/smoke-test.sh` (`PUMPKIN_VERSION`) | `README.md`, `docs/install.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` (`generate-storefronts.sh` auto-parses Java/Bedrock MC versions from `PUMPKIN_VERSION`) | `docs/storefront/pumpkin.md`, Velocity `stonyperms-web/` |
| **pumpkin-plugin-api** | `stonyperms-pumpkin` | `Cargo.toml` (`[workspace.dependencies]`) + `Cargo.lock` | `crates/stonyperms-pumpkin/src/` (if WIT/SDK signatures changed), `README.md`, `docs/parity.md` | `docs/storefront/pumpkin.md` |

### 2.2 Coupled Toolchain, Build-Plugin & CI Pins (Do NOT Miss These!)
| Toolchain / Driver | Repo | All Coupled Locations That Must Move Together |
| :--- | :--- | :--- |
| **Go toolchain & linter** | `stonyperms-gate` | `go.mod` (`go X.Y.Z`) + `.github/workflows/ci.yml` (`golangci-lint-action` `version` compatible with that Go release) + `docs/storefront/gate.md` (`generate-storefronts.sh`). |
| **Java version** | `stonyperms-java` | `build.gradle.kts` (`options.release`), all 5 subproject `build.gradle.kts` (`JavaVersion.VERSION_*`), `fabric/src/main/resources/fabric.mod.json` (`"java"`), AND all 4 workflow jobs: `.github/workflows/ci.yml` (`build`, `sql-live`), `.github/workflows/live-smoke.yml`, `.github/workflows/release.yml`. |
| **Gradle plugins & wrapper** | `stonyperms-java` | `fabric/build.gradle.kts` (`net.fabricmc.fabric-loom`), `neoforge/build.gradle.kts` (`net.neoforged.moddev`), `paper/build.gradle.kts` & `velocity/build.gradle.kts` (`com.gradleup.shadow`), `gradle/wrapper/gradle-wrapper.properties`. |
| **SQL drivers** | `stonyperms-gate` & `stonyperms-java` | Gate: `go.mod` (`modernc.org/sqlite`, `go-sql-driver/mysql`, `pgx/v5`). Java: `core/build.gradle.kts`, `fabric/build.gradle.kts` (`include(...)`), `neoforge/build.gradle.kts` (`jarJar(...)`) — keep `HikariCP`, `sqlite-jdbc`, `mariadb-java-client`, `postgresql` identical across `core`, `fabric`, and `neoforge`! |
| **Rust toolchain & `wasi-sdk`** | `stonyperms-pumpkin` | `rust-toolchain.toml` (`channel`, `targets`) MUST match `RUST_TOOLCHAIN` & `WASM_TARGET` in BOTH `.github/workflows/ci.yml` AND `.github/workflows/release.yml` (CI enforces `grep -Fq`!). Also check `Cargo.toml` (`rust-version`) and `WASI_SDK_VERSION` in `ci.yml` (`sqlite` job). |

### Never Hand-Edit
- `docs/storefront/*.md` in any repo (always run `./scripts/generate-storefronts.sh`)
- `stonyperms-java/velocity/src/main/resources/stonyperms-web/*` (always edit `../stonyperms-gate/web/` and run `./scripts/sync-web-assets.sh`)
- `stonyperms-java/core/src/test/resources/spec/*` or `stonyperms-pumpkin/spec/*` (never alter `spec/` during upstream bumps)
- `CHANGELOG.md` (workflow-generated on release)

---

## 3. Per-Platform Upgrade Recipes

### 3.1 Minekube Gate (`stonyperms-gate`)
1. Read upstream release notes (`gh release view <tag> -R minekube/gate`) for Go version bumps,
   event/proxy API changes, or MC protocol bumps.
2. Bump dependency:
   ```bash
   cd ../stonyperms-gate
   go get go.minekube.com/gate@<tag>
   go mod tidy
   ```
3. Fix any compile/API changes while keeping exact Gate ↔ Velocity HTTP/SSE hub parity (`AGENTS.md`).
4. Verify (`go build ./...`, `go vet ./...`, `go test -race -count=1 ./...`, `./scripts/generate-storefronts.sh`).
5. If supported MC versions changed, update `web/{app.js,wiki-data.js}`, `README.md`, and run
   `../stonyperms-java/scripts/sync-web-assets.sh`.

### 3.2 Velocity (`stonyperms-java`)
1. Bump `val velocityApiVersion` in `velocity/build.gradle.kts`.
2. Build & test:
   ```bash
   cd ../stonyperms-java
   ./gradlew :core:test :velocity:test :velocity:build --no-daemon
   ./scripts/live-smoke.sh velocity
   ./scripts/generate-storefronts.sh
   ```

### 3.3 Paper & Folia (`stonyperms-java`)
1. Bump `val paperApiVersion` in `paper/build.gradle.kts`.
2. **Check `paper/src/main/resources/plugin.yml`:**
   - Keep `folia-supported: true`.
   - Keep `api-version` at the **lowest compatible `26.x` line** (currently `'26.1'`) unless a newer
     Paper API strictly requires raising it — raising `api-version` unnecessarily breaks Folia when
     Folia lags Paper by a minor version (Section 7.2).
3. If Paper graduated from `-beta` to `-stable`, clean up beta notes in `paper/build.gradle.kts`,
   `docs/limitations.md`, `scripts/generate-storefronts.sh`, and `../stonyperms-gate/web/{app.js,wiki-data.js}`
   (+ `./scripts/sync-web-assets.sh`).
4. Build, unit-test, and run live headless smoke (including Folia!):
   ```bash
   cd ../stonyperms-java
   ./gradlew :paper:test :paper:build --no-daemon
   ./scripts/live-smoke.sh --chaos velocity paper folia
   ./scripts/generate-storefronts.sh
   ```

### 3.4 Fabric Loader & Fabric API (`stonyperms-java`)
1. Bump `val loaderVersion` and/or `val fabricApiVersion` in `fabric/build.gradle.kts`.
2. **Quilt-preservation rules:**
   - Do **NOT** raise `fabricloader` in `fabric/src/main/resources/fabric.mod.json` above `>=0.18.4`
     unless our code actually calls a newer `net.fabricmc.loader.api` method.
   - Zero `net.fabricmc.loader.impl.*` or `net.fabricmc.fabric.impl.*` imports (`QuiltCompatibilityTest`).
   - Never add `quilt.mod.json` (Section 7.3).
3. Build, unit-test, and run live smoke:
   ```bash
   cd ../stonyperms-java
   ./gradlew :fabric:test :fabric:build --no-daemon
   ./scripts/live-smoke.sh --chaos velocity fabric
   ./scripts/generate-storefronts.sh
   ```

### 3.5 Quilt Loader (`stonyperms-java`)
1. Remember: **QSL and QFAPI are discontinued.** Quilt Loader natively loads
   `stonyperms-java-fabric-*.jar` alongside standard `fabric-api` and `fabric-permissions-api`.
2. Update `VERIFIED_QUILT_LOADER` in `scripts/check-upstream.py` to the new full release version.
3. Run real headless Quilt verification:
   ```bash
   cd ../stonyperms-java
   ./scripts/live-smoke.sh --build --chaos velocity quilt
   ```
   Confirm `loader=Quilt`, `sse=connected`, write-back, JiJ loading, and zero errors.
4. Update `docs/limitations.md`, `scripts/generate-storefronts.sh`, and
   `../stonyperms-gate/web/{app.js,wiki-data.js}` (+ `./scripts/sync-web-assets.sh`).

### 3.6 NeoForge (`stonyperms-java`)
1. Bump `val neoForgeVersion` in `neoforge/build.gradle.kts` (and `net.neoforged.moddev` if required).
   Note: `neoforge.mods.toml` automatically derives `[${minecraftVersion},)` and
   `[${minecraftVersion},${minecraftNextMinor})` via Gradle `processResources` — verify the expanded
   file inside the built jar!
2. If NeoForge graduated from `-beta` to full release, remove beta caveats in `docs/limitations.md`,
   `scripts/generate-storefronts.sh`, and `../stonyperms-gate/web/{app.js,wiki-data.js}` (+ sync).
3. Verify:
   ```bash
   cd ../stonyperms-java
   ./gradlew :neoforge:test :neoforge:build --no-daemon
   ./scripts/live-smoke.sh --chaos velocity neoforge
   ./scripts/generate-storefronts.sh
   ```

### 3.7 Compile-Time Bridge APIs (`fabric-permissions-api`, `PlaceholderAPI`)
1. Bump the version in `fabric/build.gradle.kts` or `paper/build.gradle.kts`.
2. Run module tests plus `./scripts/live-smoke.sh --interop velocity <paper|fabric>`.

### 3.8 PumpkinMC Host & `pumpkin-plugin-api` (`stonyperms-pumpkin`)
1. Read upstream release notes (`gh release view <tag> -R Pumpkin-MC/Pumpkin`).
2. **Host-only update** (compatible WIT/ABI):
   - First test the current WASM component against the new host:
     ```bash
     cd ../stonyperms-pumpkin
     cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3
     PUMPKIN_VERSION='<new-tag>' ./scripts/smoke-test.sh --mode both
     ```
   - If green, bump `PUMPKIN_VERSION` in `scripts/smoke-test.sh` (remember `scripts/live-check.sh`
     does not pin a version; `scripts/generate-storefronts.sh` automatically extracts Java & Bedrock
     MC versions from `PUMPKIN_VERSION`). Update `README.md`, `docs/install.md`, run
     `./scripts/generate-storefronts.sh`, and update `../stonyperms-gate/web/{app.js,wiki-data.js}`
     (+ `./scripts/sync-web-assets.sh`).
3. **`pumpkin-plugin-api` crate / WIT update**:
   - Bump `pumpkin-plugin-api` in `Cargo.toml`, run `cargo update -p pumpkin-plugin-api`, adapt any
     WIT/SDK bindings in `crates/stonyperms-pumpkin/src/`, and run the full Rust + WASM + smoke +
     Gate interop pipeline (and `--features sqlite` if `wasi-sdk` is installed locally; otherwise
     route via Branch + PR so CI's `sqlite` job validates it before merge!).

### 3.9 Coordinated New Minecraft Line Bump (e.g. `26.4.1` → `26.5`)
Execute in strict order so the family never splits across mismatched Minecraft lines:

1. **Readiness check:** Confirm compatible releases exist for Gate, Fabric Loader + Fabric API +
   `fabric-permissions-api`, Paper (prefer STABLE), NeoForge (prefer full release), and check
   Folia/Quilt/Pumpkin status (document any temporary lag explicitly in `docs/limitations.md`).
2. **Update Gate first** (`stonyperms-gate/go.mod`).
3. **Update Java adapters together** (`paper`, `fabric`, `neoforge`, `velocity`):
   - Bump `minecraftVersion` in both `fabric/build.gradle.kts` and `neoforge/build.gradle.kts`.
   - Update `fabric/src/main/resources/fabric.mod.json` `"minecraft"` range (e.g. `"~26.5"`).
   - Check `paper/src/main/resources/plugin.yml` `api-version` (keep lowest compatible `26.x` if Folia
     trails!).
   - Verify `fabric-loom` and `net.neoforged.moddev` plugin versions support the new MC release.
4. **Update Pumpkin** (`PUMPKIN_VERSION` / `pumpkin-plugin-api`) if a matching release exists.
5. **Update the headless MC protocol smoke bot (`scripts/mc2641-smoke-bot.py`) authoritatively — NEVER guess packet IDs!**
   Download the official Mojang server jar for the new MC version from `piston-meta.mojang.com`, then
   extract exact `protocol_version` and every login/configuration/play packet ID directly from the jar:
   ```bash
   mkdir -p /tmp/mc-proto-extract && cd /tmp/mc-proto-extract
   # 1. Exact protocol_version from version.json inside the Mojang server jar:
   unzip -p server.jar version.json | python3 -m json.tool
   # 2. Authoritative packet ID registry (writes generated/reports/packets.json):
   java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports
   python3 -c 'import json; d=json.load(open("generated/reports/packets.json")); print(list(d.keys()))'
   ```
   Update `PROTOCOL_VERSION` and the `SB_*` / `CB_*` constants in `scripts/mc2641-smoke-bot.py` from
   `generated/reports/packets.json` (and clean up `/tmp/mc-proto-extract`).
6. **Update docs, web UI, and storefronts across all 3 repos**, sync `web/` into Velocity, and run
   **Tier 1 + Tier 2 + Tier 3** (Section 4) via **Branch + PR** (Section 6).

### 3.10 Toolchain, Build-Plugin & Security/CVE Updates
- Update every coupled pin listed in **Section 2.2** in the same commit/PR.
- Run security checks when bumping dependencies or toolchains:
  - Go: `govulncheck ./...` (if installed)
  - Rust: `cargo audit` (if installed)
  - Review upstream release notes for breaking config/auth/TLS/SQL-driver changes.

---

## 4. Zero-Human-Testing Verification Pyramid

Never skip a tier when it applies. Use ephemeral loopback ports and temp directories, and clean up
all background processes and temp dirs afterward.

### Tier 1 — Mandatory on EVERY Update
```bash
# stonyperms-gate
(cd ../stonyperms-gate && \
  ./scripts/git-version.sh && \
  (cd spec && sha256sum -c SHA256SUMS) && \
  ./scripts/generate-storefronts.sh --check && \
  node --check web/app.js && node --check web/wiki-data.js && node --check web/demo-data.js && \
  python3 -B -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 -B scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  go vet ./... && \
  go test -race -count=1 ./...)

# stonyperms-java
(cd ../stonyperms-java && \
  ./scripts/git-version.sh && \
  (cd core/src/test/resources/spec && sha256sum -c SHA256SUMS) && \
  ./scripts/sync-web-assets.sh --check-upstream && \
  ./scripts/generate-storefronts.sh --check && \
  python3 -B -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 -B scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  ./gradlew build check --no-daemon && \
  ./scripts/collect-release-assets.sh "$(./scripts/git-version.sh)" dist)

# stonyperms-pumpkin
(cd ../stonyperms-pumpkin && \
  ./scripts/git-version.sh && \
  (cd spec && sha256sum -c SHA256SUMS) && \
  ./scripts/generate-storefronts.sh --check && \
  python3 -B -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 -B scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  cargo fmt --all -- --check && \
  cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets --locked -- -D warnings && \
  cargo test --workspace --locked && \
  cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3)

# Cross-repo parity (enforces spec, web, storefronts, playbook, watcher tests & shellcheck)
../stonyperms-gate/scripts/check-family-parity.sh
```

### Tier 2 — Real Headless Server Boot & Protocol Bot (Mandatory for ANY runtime/platform bump)
1. **Java stack (Velocity + Paper + Fabric + NeoForge + Folia + Quilt):**
   ```bash
   ../stonyperms-java/scripts/live-smoke.sh --build <targets>   # or `all` / `full`
   ```
2. **Pumpkin stack (real host standalone + bridge + Gate interop):**
   ```bash
   ../stonyperms-pumpkin/scripts/smoke-test.sh --mode both
   GATE_DIR=../stonyperms-gate ../stonyperms-pumpkin/scripts/interop-check.sh --require
   ```
3. **Gate proxy:**
   ```bash
   (cd ../stonyperms-gate && go test -race -count=1 -run TestRealGateProxyPluginBootSmoke ./...)
   ```

### Tier 3 — Concurrency, Chaos, Interop & Upgrade-Migration Verification
Mandatory for Minecraft line bumps, core adapter/cache/SSE/scheduler/storage/config changes, or
Paper/Folia/Quilt/NeoForge/Pumpkin major updates. Every check is a real runnable command:

1. **25-bot concurrency burst + Velocity `SIGKILL` recovery chaos (built into `live-smoke.sh`):**
   ```bash
   ../stonyperms-java/scripts/live-smoke.sh --build --chaos <targets>   # e.g. `full` or `velocity paper folia`
   ```
   - Launches `25` concurrent protocol bots (`STONYPERMS_CHAOS_BOTS=25`) verifying zero watchdog
     stalls, zero `ConcurrentModificationException`, and zero off-thread region/world exceptions.
   - `kill -9`s Velocity mid-session, restarts it on the same port/DB, and asserts SSE auto-reconnect
     plus live post-recovery write propagation with zero backend reload.

2. **Third-party plugin/mod coexistence (built into `live-smoke.sh`, Modrinth API + SHA-512 verified):**
   ```bash
   ../stonyperms-java/scripts/live-smoke.sh --interop <targets>         # resilient fallback on CDN hiccup
   ../stonyperms-java/scripts/live-smoke.sh --interop-strict <targets>  # fail if any plugin cannot resolve
   ```
   - Co-loads `VaultUnlocked`, `PlaceholderAPI`, `EssentialsX`, `WorldEdit`, `TAB` (Paper/Folia) and
     `WorldEdit`, `Spark`, `TAB` (Fabric/Quilt/NeoForge) with cached SHA-512 verification.
   - For Pumpkin, co-load a second real WASM component alongside `stonyperms_pumpkin.wasm` when
     verifying major host/WIT bumps.

3. **State-Migration & Mixed-Version Rolling-Upgrade Verification (built into `upgrade-verify.sh`;
   mandatory when touching storage, config versions, HTTP/SSE contracts, or cutting a release):**
   ```bash
   ../stonyperms-java/scripts/upgrade-verify.sh --build                  # upgrades from latest GitHub release
   ../stonyperms-java/scripts/upgrade-verify.sh --from-tag v0.5.0        # pin a specific baseline release
   ```
   - Downloads the previous GitHub Release jars + verifies their `SHA256SUMS`.
   - **Rolling Direction 1:** Boots the previous-release Velocity hub alongside the new `HEAD` Paper
     backend, verifying SSE connect and live write-back.
   - **In-place SQLite/config migration:** Stops the previous-release hub, swaps ONLY the Velocity jar
     to `HEAD` against the existing SQLite DB & config, and verifies zero errors plus 100% preserved
     groups, wildcards, negation, contexts, prefixes, tracks, users, and audit logs.
   - **Rolling Direction 2:** Boots the previous-release Paper backend alongside the upgraded `HEAD`
     Velocity hub, verifying SSE connect, live write-back, group sync, and a live MC `26.4.1` bot
     login/chat/clickable-editor check.

### Tier 4 — Local Real-Client Visual & Browser Verification (Mandatory for Chat/Tablist/UI/Forwarding Changes)
When touching display formatting (hex colors, prefixes/suffixes, tablist, clickable chat components),
proxy forwarding, Brigadier command sync, Pumpkin chat events, or `web/` UI assets, run both real
rendered verification suites locally (zero manual launching needed):

1. **Real Minecraft client visual & live-session suite (`horizon-verify.sh` via Horizon `--offscreen`):**
   ```bash
   ../stonyperms-java/scripts/horizon-verify.sh --build --screenshots /tmp/sp-horizon-shots all
   # or subset: paper | switch | web | fabric | neoforge | folia | pumpkin
   ```
   - Drives a real `horizon-client --offscreen` instance via `horizon-ctl` across Velocity modern
     forwarding → Paper (including live `/server survival` context switching between two backends),
     Fabric, NeoForge, Folia (auto-activates when Folia matches `PAPER_MC_VER`), and PumpkinMC.
   - Verifies mid-session rank grants without relogging (denied → live Brigadier resync → allowed),
     24-bit `&#RRGGBB` hex + Unicode/special-char rendering in chat and tablist, clickable editor URL
     components, unbroken **Browser UI → Velocity SQLite → SSE → Paper → Horizon** live-save E2E,
     exact-second temporary permission expiry, live Nether world-context swaps (`world=world_nether`),
     and PumpkinMC `TextComponent` formatting, producing inspectable PNG screenshots.

2. **StonyPermsWeb headless Chromium interactive E2E smoke (`web-smoke.mjs`):**
   ```bash
   node ../stonyperms-gate/scripts/web-smoke.mjs --screenshots /tmp/sp-horizon-shots
   # or against a live Gate/Velocity hub session:
   node ../stonyperms-gate/scripts/web-smoke.mjs --url http://127.0.0.1:8737 --session <token>
   ```
   - Zero-dependency Node CDP check against local headless Chromium verifying interactive navigation
     (`Home`, `Wiki`, `Verbose Viewer` demo, `Permission Tree` demo), live editor group select → add
     permission → click Save → `POST /v1/editor/sessions/<token>/save` confirmation, desktop
     (`1440×900`) and mobile (`390×844`) layout, zero JS exceptions, zero console errors, zero failed
     assets, zero broken images, and zero clipped mobile navbar controls.

---

## 5. Failure-Handling & Rollback Discipline

- **Fixable breaking API change in upstream:** Adapt our code cleanly without weakening tests or
  touching `spec/` fixtures, add a targeted regression unit test, pass Tiers 1–3, and append the
  lesson to Section 7.
- **Genuine upstream regression or missing ecosystem piece** (e.g. upstream server crashes on boot,
  Quilt still below `fabric-api`'s `fabricloader` floor, ModDev/Loom lacks MC support):
  - **Never** ship a hack, skip a test, edit `spec/`, or push broken code to `main`.
  - Leave `main` clean and green.
  - Check existing comments on the issue to avoid duplicate spam, post a concise technical blocker
    note with exact failing command/error, and stop cleanly.
- **Cross-repo atomicity:** Finish and locally verify **all** touched repositories **before**
  pushing **any** of them. Push/merge in dependency order:
  `stonyperms-gate` → `stonyperms-java` → `stonyperms-pumpkin`. If an earlier repo's CI fails, stop
  immediately and fix or revert before touching downstream repos.

---

## 6. Branch + PR Gate, CI Verification & Issue Closure Protocol

### 6.1 Choosing Branch + PR vs Direct Push
- **Use Branch + PR (`chore/upstream-<scope>`) — MANDATORY whenever:**
  - Any required CI job cannot run locally (`go` unavailable locally, `wasi-sdk` unavailable for
    Pumpkin SQLite WASM, no local PostgreSQL 17 / MariaDB 11 for `sql-live`), OR
  - The change is a coordinated Minecraft line bump or touches shared contracts/workflows.
  ```bash
  git checkout -b chore/upstream-<scope>
  git add ...
  git commit -m "chore: bump <platform> to <version>"   # NO AI commit trailers!
  git push -u origin HEAD
  gh pr create --title "chore: bump <platform> to <version>" --body "Resolves #<num> ..."
  gh pr checks --watch
  # Merge ONLY after EVERY required CI check is green:
  gh pr merge --squash --delete-branch
  ```
- **Direct push to `main`** is allowed **only** when **every** required CI check for that repo ran
  and passed locally (and `git pull --ff-only origin main` was verified right before pushing). Even
  then, confirm `gh run list -R andreisugu/<repo> --limit 3` goes green before closing issues!

### 6.2 Final Checklist Before Closing Issues
1. Verify `git status` is clean in all 3 repos (zero stray artifacts, temp dirs, or `__pycache__/`).
2. Re-run `python3 -B scripts/check-upstream.py --dry-run` in every updated repo and verify the
   bumped upstream prints `Up to date`.
3. Confirm **no AI commit trailers** (`Co-Authored-By`, `Generated by`, `Signed-off-by`, etc.) and
   **no secrets/tokens** exist in commits.
4. Confirm GitHub Actions CI (`ci.yml`, `sql-live`, `live-smoke.yml`, `sqlite`) is **green** on the
   merged `main` commit.
5. Close each resolved `upstream-release` issue with evidence:
   ```bash
   gh issue close <number> -R andreisugu/<repo> --comment \
     "Updated to <version> in <commit-sha> (CI green). Verified with unit tests, live headless smoke, and family parity checks."
   ```
6. **Coordinated versioned release (`vX.Y.Z`) — only when requested or ready to cut a release:**
   Tag all three repos together, verified before and after with:
   ```bash
   ./scripts/check-release-parity.sh --local vX.Y.Z
   # tag & push vX.Y.Z across stonyperms-gate, stonyperms-java, stonyperms-pumpkin
   ./scripts/check-release-parity.sh vX.Y.Z
   ```

---

## 7. Hard-Won Invariants & Pitfall Registry (Living Section)

Every item below was discovered by real live testing or adversarial audits. **Do not regress any of
these, and append new entries across all 3 repos whenever future upgrades uncover new pitfalls:**

1. **Paper `PermissionAttachment` O(N²) Watchdog Freeze:**
   Never call `attachment.setPermission(node, val)` in a loop for hundreds of nodes — Bukkit calls
   `recalculatePermissions()` on every call (`O(N²)`), causing `19s+` freezes at 25 concurrent
   players. Batch updates into the backing map and call `recalculatePermissions()` **once** per
   player refresh (`PaperPermissionApplier`).
2. **Folia `api-version` Compatibility & Region Threads:**
   Keep `paper/src/main/resources/plugin.yml` `api-version` at the lowest compatible `26.x` value
   (`'26.1'`) whenever Folia trails Paper by a minor version so one jar loads cleanly on both Paper
   and Folia. Route all Folia mutations through `EntityScheduler`, `GlobalRegionScheduler`, and
   `AsyncScheduler` — never Bukkit's removed global main thread.
3. **Quilt Loader 2026 Architecture (No `quilt.mod.json`, No QSL/QFAPI, 26.4 `PermissionPredicates.custom`):**
   QSL and QFAPI were discontinued in 2025/2026. Quilt Loader runs standard Fabric mods + standard
   `fabric-api`. **Never add `quilt.mod.json`** to `:fabric` (Quilt's `scanZip` stops scanning and
   ignores `fabric.mod.json` + its Loom Jar-in-Jar list!). Keep `fabricloader` conservative
   (`>=0.18.4`) and zero `net.fabricmc.*.impl` imports (`QuiltCompatibilityTest`).
   `StonyPermsFabricMod` uses `PermissionPredicates.custom`, added in MC `26.4`
   `fabric-permission-api-v1` (absent in `26.3`), so `fabric.mod.json` must stay `"~26.4"`;
   `live-smoke.sh` activates live Quilt execution automatically once Quilt Loader provides
   `fabricloader >= 0.20.0` for `26.4.1`.
4. **Hub Restart / ETag Generation / Revision Regression:**
   On hub `SIGKILL` + restart (including with a fresh/lower revision DB), adapters must clear stale
   `ETag`/revision state and call `refreshAll()` on SSE reconnect (`SnapshotCache`,
   `StonyPermsEventStream`, Pumpkin `cache.rs` / `sse.rs`), and hubs include a boot generation token
   in ETags so clients never wedge on `304 Not Modified`.
5. **Fabric & NeoForge Main-Thread Safety:**
   Never call `server.getAllLevels()`, player lookups, or command-tree resyncs from SSE or HTTP I/O
   threads — always hop onto the server thread via `server.execute(...)`.
6. **Refresh Coalescing (`RefreshGate`):**
   If an SSE invalidation arrives while a refresh is already in flight, set `RETRY_REQUESTED` and
   re-run when the in-flight request finishes instead of dropping the invalidation.
7. **Pumpkin Chat Formatting, Config Overrides & SemVer Build Metadata:**
   Pumpkin's `PlayerChatEvent` wraps `chat.message` in `<Player> {message}` as plain text without
   parsing `§`/`&`. To apply prefix/suffix colors cleanly without double-names or raw `§` codes,
   `stonyperms-pumpkin` cancels `PlayerChatEvent` and sends a styled `TextComponent` built via
   `TextComponent::from_legacy_string_with_code` + `add_child(TextComponent::text(&raw_message))`
   (preventing player chat color injection). Everything after `+` in Pumpkin tags
   (`0.3.1+26.4.1-26.70`) is SemVer build metadata, NOT a prerelease; only `-...` before `+`
   (`0.1.0-dev+...`) is a prerelease. Pumpkin `0.3.1+` uses `pumpkin.toml`
   (`[plugins]` `ask_permission_confirmation = false` + `[plugins.overrides."stonyperms-pumpkin"]`
   `allowed_permissions = [...]`) for non-interactive headless permissions.
8. **NeoForge Opt-In `IPermissionHandler`:**
   NeoForge defaults to `neoforge:default_handler` unless `permissionHandler = "stonyperms:handler"`
   is set in `config/neoforge-synced.toml`.
9. **Upstream Watcher Hygiene:**
   Keep `scripts/check-upstream.py` 100% Python 3 stdlib, strictly unit-tested
   (`scripts/test_check_upstream.py`), and never commit `__pycache__/` or `*.pyc`.
10. **Process Cleanup in Shell Scripts:**
    Never use `pkill -f <pattern>` when the script's own command line matches `<pattern>`. Track
    explicit PIDs (`$!`) and clean up via `trap`.
11. **No Hardcoded MC Versions in Mod Metadata or StoreFront Generators:**
    `neoforge/src/main/resources/META-INF/neoforge.mods.toml` expands `${minecraftVersion}` and
    `${minecraftNextMinor}` from `neoforge/build.gradle.kts`, and
    `stonyperms-pumpkin/scripts/generate-storefronts.sh` parses Java/Bedrock MC versions directly
    from `PUMPKIN_VERSION` in `scripts/smoke-test.sh`. Never re-introduce hardcoded version literals.
12. **Rust Toolchain CI Gate (`stonyperms-pumpkin`):**
    `ci.yml` runs a strict `grep -Fq` verifying `rust-toolchain.toml` matches `RUST_TOOLCHAIN` and
    `WASM_TARGET`. Always update `rust-toolchain.toml`, `ci.yml`, and `release.yml` together.
13. **`storefront-sync.yml` Bot-Commit Race & Trigger Coverage:**
    `.github/workflows/storefront-sync.yml` pushes commits directly to `main` when pin files change
    (including `scripts/smoke-test.sh` in `stonyperms-pumpkin`). Always `git fetch && git pull --ff-only`
    before editing and run `./scripts/generate-storefronts.sh` locally so the bot becomes a no-op.
14. **Authoritative MC Protocol Extraction & Fill v3 Channel Selection:**
    Extract `protocol_version` and packet IDs directly from Mojang's official `server.jar` via
    `java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports` (`packets.json`).
    In `live-smoke.sh`, `fetch_fill_jar` prefers `STABLE`/`DEFAULT` builds and falls back to latest
    only on prerelease MC lines.
15. **Live Brigadier Resync & Velocity Proxy Command Routing:**
    Paper must call `player.updateCommands()` on snapshot changes and `applyUnavailable` (matching
    Fabric/NeoForge `sendCommands`), so players granted or revoked `/stonyperms` mid-session get
    updated tab-completion without relogging. Through Velocity, `/stonyperms` hits the proxy hub
    command; backend Paper commands are reachable via `/stonyperms:stonyperms`.
16. **24-Bit Hex Colors (`&#RRGGBB`) & StonyPermsWeb Mobile Viewport Layout:**
    Preserve `&#RRGGBB`/`§#RRGGBB` support across `DisplayFormat`, Paper (`LEGACY_HEX_SERIALIZER`),
    Fabric (`FabricLegacyText`), and NeoForge (`NeoForgeLegacyText`) so hex prefixes/suffixes render
    consistently in chat and tablist instead of leaking literal `#RRGGBB` text. Whenever touching
    `web/`, run `node scripts/web-smoke.mjs` to catch JS exceptions, broken assets, and clipped
    mobile navbar controls at `390×844`.
17. **Pumpkin Market WASM 5 MiB Upload Ceiling:**
    Pumpkin Market rejected the `v0.5.14` standard WASM at 5,401,299 bytes with HTTP 413
    (`WASM file too large`), while `v0.5.13` at 5,081,947 bytes was accepted. Keep the shipped
    standard component below 5 MiB (5,242,880 bytes) via the workspace release profile
    (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`).
    `release.yml` fails before upload if the Market artifact exceeds the ceiling; validate the
    optimized component with the real Pumpkin smoke tests before tagging.
