# StonyPerms Family — Autonomous Updater's Playbook

> **Audience:** Autonomous coding agents and maintainers responding to `upstream-release` GitHub
> issues or requests like *"there are outdated issues, please update"*.
>
> **Goal:** Execute upstream Minecraft, proxy, server, loader, and dependency upgrades across
> `stonyperms-gate`, `stonyperms-java`, and `stonyperms-pumpkin` with **zero regressions, zero
> manual human testing, zero cross-repo drift, and zero broken releases**.
>
> **Living Document Rule:** This playbook is canonical in `stonyperms-gate/docs/updater-playbook.md`,
> mirrored byte-for-byte into `stonyperms-java/docs/updater-playbook.md` and
> `stonyperms-pumpkin/docs/updater-playbook.md`, and enforced by `scripts/check-family-parity.sh`.
> **Whenever an upgrade uncovers a new upstream quirk, protocol change, test trick, or failure mode,
> update Section 7 of this playbook in all three repos before finishing.**

---

## 0. Definition of "Done" (No Human Testing Standard)

An upgrade is **NOT done** when it merely compiles. It is done **only** when every applicable item
below is proven with real command output:

1. **Pins updated accurately** in the canonical build/script files (never hand-editing generated
   files).
2. **All static, lint, unit, and conformance tests pass** across every touched repository.
3. **Real headless server verification passes** against the actual upgraded server/proxy runtime
   (not mocks alone), exercising real plugin loading, permission evaluation, bridge HTTP/SSE sync,
   write-back, commands, and persistence.
4. **Protocol bot + concurrency/chaos/interop verification passes** whenever the upgrade touches a
   Minecraft line, server/loader runtime, bridge/SSE/cache layer, or chat/permission applier.
5. **Derived surfaces are regenerated and synced**: `docs/storefront/*`, `web/` → Velocity mirror,
   `docs/limitations.md`, `README.md`, `docs/install.md`, and `scripts/check-family-parity.sh`
   exits `0`.
6. **Upstream watcher self-check passes**: `python3 scripts/check-upstream.py --dry-run` reports
   the upgraded upstream(s) as **Up to date** with zero errors.
7. **Clean git history & issue hygiene**: committed with **no AI commit trailers**, pushed to
   `origin main`, and the resolved `upstream-release` GitHub issue(s) are closed with exact commit
   SHAs and verification evidence.

---

## 1. Autonomous Intake & Triage Protocol

When told *"there are issues about being outdated, please update"* (or similar), start by listing
all open `upstream-release` issues across all three repositories in one command:

```bash
for repo in andreisugu/stonyperms-gate andreisugu/stonyperms-java andreisugu/stonyperms-pumpkin; do
  echo "=== $repo ==="
  gh issue list -R "$repo" --label upstream-release --state open \
    --json number,title,labels,url,createdAt
done
```

Read the full body of each open issue (`gh issue view <num> -R <repo>`), then classify it before
editing anything:

| Issue Type | Action Policy |
| :--- | :--- |
| **Same-MC-line full release** (Gate `vX.Y.Z`, Velocity `X.Y.Z`, Fabric Loader, Fabric API on current MC, `fabric-permissions-api`, `PlaceholderAPI`, Pumpkin host/API on current MC) | **Update immediately.** |
| **Beta → Stable graduation on current MC line** (`Paper <mc>-stable`, `NeoForge <mc>.x` without `-beta`) | **Update immediately** and remove beta caveats from `docs/limitations.md`, `scripts/generate-storefronts.sh`, and `web/`. |
| **Folia `STABLE` on current MC line** | **Verify immediately** by booting real Folia with `stonyperms-java-paper-*.jar`, run live smoke + concurrency checks, and update Folia notes in docs/storefronts/web. |
| **Quilt Loader full release** | **Verify immediately**: check `quilt.mod.json` `provides.fabricloader` (printed in the issue). If it satisfies `fabric-api`'s `fabricloader` floor on our pinned MC line, boot real Quilt Loader + standard `fabric-api` on our MC line, update `VERIFIED_QUILT_LOADER` in `stonyperms-java/scripts/check-upstream.py`, and update docs/storefronts/web. If it still provides an older `fabricloader` (e.g. `0.19.x` when `fabric-api` needs `>=0.20.0`), test on the highest compatible MC line, update `VERIFIED_QUILT_LOADER`, and keep the limitation documented clearly. |
| **New Minecraft full release** (e.g., `26.5` or `26.4.2`) | **Check full-stack readiness first.** Never bump `minecraftVersion` in isolation if core adapters (Fabric API, Paper, NeoForge, Pumpkin, Gate) have no compatible release yet. See **Section 3.9 (Coordinated MC Line Bump)**; if blocked waiting for upstream adapters, leave `main` untouched and comment on the Minecraft issue listing which upstreams are ready vs pending. |

**Strict Prerelease Rule:** Never replace a stable pin with a prerelease (`-alpha`, `-beta`, `-rc`,
`-SNAPSHOT`) unless intentionally moving the entire family onto a new Minecraft release whose
server ecosystem is still in beta (and if doing so, document the exact beta boundary in
`docs/limitations.md`).

---

## 2. Canonical Pin & Co-Change Map

Every version in the StonyPerms family has **one source-of-truth pin** and a known set of
secondary/derived files. Always edit the source of truth first, then run the generators.

| Upstream | Repo | Source-of-Truth Pin | Secondary / Metadata Files | Generated / Synced Files |
| :--- | :--- | :--- | :--- | :--- |
| **Minekube Gate** | `stonyperms-gate` | `go.mod` (`go.minekube.com/gate`) | `README.md`, `web/{app.js,wiki-data.js}` | `docs/storefront/gate.md` (`./scripts/generate-storefronts.sh`), Velocity `stonyperms-web/` (`../stonyperms-java/scripts/sync-web-assets.sh`) |
| **Minecraft** | `stonyperms-java` (family-wide) | `fabric/build.gradle.kts` (`minecraftVersion`), `neoforge/build.gradle.kts` (`minecraftVersion`) | `paper/src/main/resources/plugin.yml` (`api-version`), `fabric/src/main/resources/fabric.mod.json` (`depends.minecraft`), `neoforge/src/main/resources/META-INF/neoforge.mods.toml`, `docs/{install,limitations}.md`, `README.md`, `stonyperms-gate/web/{app.js,wiki-data.js}`, `scripts/mc2641-smoke-bot.py` (protocol version/packets) | All 6 `docs/storefront/*.md` (`./scripts/generate-storefronts.sh` in all 3 repos), Velocity `stonyperms-web/` |
| **Velocity** | `stonyperms-java` | `velocity/build.gradle.kts` (`velocityApiVersion`) | `docs/{install,limitations}.md`, `README.md` | `docs/storefront/velocity.md` |
| **Paper / Folia** | `stonyperms-java` | `paper/build.gradle.kts` (`paperApiVersion`) | `paper/src/main/resources/plugin.yml` (`api-version` — see Section 7.2!), `docs/{install,limitations}.md`, `scripts/generate-storefronts.sh` (beta/stable wording) | `docs/storefront/paper.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` + sync |
| **Fabric Loader** | `stonyperms-java` | `fabric/build.gradle.kts` (`loaderVersion`) | `fabric/src/main/resources/fabric.mod.json` (`depends.fabricloader` — keep floor conservative for Quilt!) | `docs/storefront/fabric.md` |
| **Fabric API** | `stonyperms-java` | `fabric/build.gradle.kts` (`fabricApiVersion`) | `fabric/src/main/resources/fabric.mod.json` | `docs/storefront/fabric.md` |
| **Quilt Loader** | `stonyperms-java` | `scripts/check-upstream.py` (`VERIFIED_QUILT_LOADER`) | `docs/limitations.md`, `scripts/generate-storefronts.sh`, `stonyperms-gate/web/{app.js,wiki-data.js}` | `docs/storefront/fabric.md`, Velocity `stonyperms-web/` |
| **NeoForge** | `stonyperms-java` | `neoforge/build.gradle.kts` (`neoForgeVersion`, `net.neoforged.moddev` if needed) | `neoforge/src/main/resources/META-INF/neoforge.mods.toml`, `docs/{install,limitations}.md`, `scripts/generate-storefronts.sh` | `docs/storefront/neoforge.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` + sync |
| **fabric-permissions-api** | `stonyperms-java` | `fabric/build.gradle.kts` (`me.lucko:fabric-permissions-api:<ver>`) | `fabric/src/main/resources/fabric.mod.json` (only if min version changes) | — |
| **PlaceholderAPI** | `stonyperms-java` | `paper/build.gradle.kts` (`placeholderApiVersion`) | `docs/integrations.md` (if API changed) | — |
| **PumpkinMC Host** | `stonyperms-pumpkin` | `scripts/smoke-test.sh` (`PUMPKIN_VERSION`) | `scripts/live-check.sh`, `README.md`, `docs/install.md`, `stonyperms-gate/web/{app.js,wiki-data.js}` | `docs/storefront/pumpkin.md`, Velocity `stonyperms-web/` |
| **pumpkin-plugin-api** | `stonyperms-pumpkin` | `Cargo.toml` (`[workspace.dependencies]`) + `Cargo.lock` | `crates/stonyperms-pumpkin/src/` (if WIT/SDK signatures changed), `README.md`, `docs/parity.md` | `docs/storefront/pumpkin.md` |

### Never Hand-Edit
- `docs/storefront/*.md` in any repo (always run `./scripts/generate-storefronts.sh`)
- `stonyperms-java/velocity/src/main/resources/stonyperms-web/*` (always edit `../stonyperms-gate/web/` and run `./scripts/sync-web-assets.sh`)
- `stonyperms-java/core/src/test/resources/spec/*` or `stonyperms-pumpkin/spec/*` (always edit `../stonyperms-gate/spec/` first, regenerate `SHA256SUMS`, and sync)
- `CHANGELOG.md` (workflow-generated on release)

---

## 3. Per-Platform Upgrade Recipes

### 3.1 Minekube Gate (`stonyperms-gate`)
1. Inspect upstream release notes (`gh release view <tag> -R minekube/gate`) for Go version bumps,
   proxy/event API changes, or MC protocol version changes.
2. Bump dependency:
   ```bash
   cd ../stonyperms-gate
   go get go.minekube.com/gate@<tag>
   go mod tidy
   ```
3. Fix any compile/API changes; keep Gate ↔ Velocity HTTP/SSE hub parity intact (`AGENTS.md`).
4. Verify:
   ```bash
   go build ./...
   go vet ./...
   go test -race -count=1 ./...
   ./scripts/generate-storefronts.sh
   ```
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
3. Confirm `live-smoke.sh velocity` passes all HTTP/SSE/Web-UI/SQLite-restart checks with zero
   errors.

### 3.3 Paper & Folia (`stonyperms-java`)
1. Bump `val paperApiVersion` in `paper/build.gradle.kts`.
2. **Check `paper/src/main/resources/plugin.yml`:**
   - Keep `folia-supported: true`.
   - Keep `api-version` at the **lowest compatible `26.x` line** (currently `'26.1'`) unless a newer
     Paper API strictly requires raising it — raising `api-version` needlessly breaks Folia when
     Folia lags Paper by a minor version (see Section 7.2).
3. If Paper graduated from `-beta` to `-stable`:
   - Remove the beta warning banner in `paper/build.gradle.kts` comment, `docs/limitations.md`,
     `scripts/generate-storefronts.sh`, and `../stonyperms-gate/web/{app.js,wiki-data.js}` (then
     run `./scripts/sync-web-assets.sh`).
4. Build, unit-test, and run live headless smoke:
   ```bash
   cd ../stonyperms-java
   ./gradlew :paper:test :paper:build --no-daemon
   ./scripts/live-smoke.sh velocity paper
   ./scripts/generate-storefronts.sh
   ```
5. **Folia check:** Whenever Paper changes `api-version`, scheduler calls, or `PermissionAttachment`
   logic — or whenever a Folia `STABLE` issue opens — boot a real headless Folia server from
   PaperMC Fill v3 with `stonyperms-java-paper-*.jar` and verify startup, bridge SSE sync,
   `/stonyperms status`, player join + permission attachment on `EntityScheduler`, and zero
   region-thread exceptions.

### 3.4 Fabric Loader & Fabric API (`stonyperms-java`)
1. Bump `val loaderVersion` and/or `val fabricApiVersion` in `fabric/build.gradle.kts`.
2. **Quilt-preservation rules:**
   - Do **NOT** raise `fabricloader` in `fabric/src/main/resources/fabric.mod.json` above `>=0.18.4`
     unless our code actually invokes a newer `net.fabricmc.loader.api` method.
   - Never import `net.fabricmc.loader.impl.*` or `net.fabricmc.fabric.impl.*` (enforced by
     `QuiltCompatibilityTest`).
   - Never add `quilt.mod.json` (see Section 7.3).
3. Build, unit-test (including `QuiltCompatibilityTest` Jar-in-Jar check), and run live smoke:
   ```bash
   cd ../stonyperms-java
   ./gradlew :fabric:test :fabric:build --no-daemon
   ./scripts/live-smoke.sh velocity fabric
   ./scripts/generate-storefronts.sh
   ```

### 3.5 Quilt Loader (`stonyperms-java`)
1. Remember: **QSL and QFAPI are discontinued.** Quilt Loader natively loads
   `stonyperms-java-fabric-*.jar` alongside standard `fabric-api` and `fabric-permissions-api`.
2. Inspect `provides.fabricloader` inside the new `quilt-loader-<ver>.jar`'s `quilt.mod.json`.
3. Boot a real headless Quilt Loader server (using the Quilt server launcher + standard `fabric-api`
   + `fabric-permissions-api` + `stonyperms-java-fabric-*.jar`) on the highest compatible MC line
   (our pinned MC line if `provides.fabricloader` satisfies `fabric-api`'s floor):
   - Confirm `loader=Quilt`, `sse=connected`, `lastError=none`, JiJ dependencies load cleanly,
     real bot join/chat/prefix/command/write-back pass, and zero Quilt/Fabric exceptions appear.
4. Update `VERIFIED_QUILT_LOADER` in `scripts/check-upstream.py`, update `docs/limitations.md`,
   `scripts/generate-storefronts.sh`, and `../stonyperms-gate/web/{app.js,wiki-data.js}` (+ sync).

### 3.6 NeoForge (`stonyperms-java`)
1. Bump `val neoForgeVersion` in `neoforge/build.gradle.kts` (and `net.neoforged.moddev` Gradle
   plugin if required by the new NeoForge release).
2. If NeoForge graduated from `-beta` to full release, update beta caveats in `docs/limitations.md`,
   `scripts/generate-storefronts.sh`, and `../stonyperms-gate/web/{app.js,wiki-data.js}` (+ sync).
3. Verify:
   ```bash
   cd ../stonyperms-java
   ./gradlew :neoforge:test :neoforge:build --no-daemon
   ./scripts/live-smoke.sh velocity neoforge
   ./scripts/generate-storefronts.sh
   ```
   Confirm `live-smoke.sh` sets `permissionHandler = "stonyperms:handler"` in
   `config/neoforge-synced.toml` and verifies `PermissionAPI` routing + `jarJar` bundling.

### 3.7 Compile-Time Bridge APIs (`fabric-permissions-api`, `PlaceholderAPI`)
1. Bump the version in `fabric/build.gradle.kts` or `paper/build.gradle.kts`.
2. Run module tests (`./gradlew :fabric:test :fabric:build` or `./gradlew :paper:test :paper:build`)
   plus live smoke against the real runtime plugin/mod jar where applicable.
3. Verify backward compatibility with existing configs and third-party plugins (VaultUnlocked,
   PlaceholderAPI, EssentialsX, WorldEdit, WorldGuard, TAB).

### 3.8 PumpkinMC Host & `pumpkin-plugin-api` (`stonyperms-pumpkin`)
1. Inspect upstream release notes (`gh release view <tag> -R Pumpkin-MC/Pumpkin`).
2. **Host-only update** (compatible WIT/ABI, e.g., Pumpkin `0.3.1` → `0.3.2`):
   - First test the **existing** compiled WASM component against the new host:
     ```bash
     cd ../stonyperms-pumpkin
     cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3
     PUMPKIN_VERSION='<new-tag>' ./scripts/smoke-test.sh --mode both
     ```
   - If compatible, bump `PUMPKIN_VERSION` in `scripts/smoke-test.sh` (and `scripts/live-check.sh`
     if pinned there), update `README.md`, `docs/install.md`, `scripts/generate-storefronts.sh`,
     and `../stonyperms-gate/web/{app.js,wiki-data.js}` (+ sync).
3. **`pumpkin-plugin-api` crate / WIT update**:
   - Bump `pumpkin-plugin-api` in `Cargo.toml`, run `cargo update -p pumpkin-plugin-api`, and adapt
     any WIT/event/command/chat bindings in `crates/stonyperms-pumpkin/src/`.
   - Verify full Rust + WASM + SQLite + live host + Gate interop pipeline:
     ```bash
     cd ../stonyperms-pumpkin
     cargo fmt --all -- --check
     cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets --locked -- -D warnings
     cargo test --workspace --locked
     cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3
     ./scripts/smoke-test.sh --mode both
     GATE_DIR=../stonyperms-gate ./scripts/interop-check.sh --require
     ./scripts/generate-storefronts.sh
     ```
   - If `wasi-sdk` is installed locally, also verify `--features sqlite` build + smoke test
     (`--mode standalone --storage sqlite`).

### 3.9 Coordinated New Minecraft Line Bump (e.g. `26.4.1` → `26.5`)
Execute in strict order so the family never splits across mismatched Minecraft lines:

1. **Readiness check:** Confirm upstream availability for:
   - Fabric Loader + Fabric API (`version_type == "release"`) + `fabric-permissions-api`
   - Paper (at least beta if MC just dropped; prefer STABLE) & Folia status
   - NeoForge (at least beta if MC just dropped; prefer full release)
   - Minekube Gate (protocol support for the new MC version)
   - PumpkinMC (check whether Pumpkin released for the new MC version or lags temporarily — note
     any lag explicitly in `docs/limitations.md` and `web/`).
2. **Update Gate first** (`stonyperms-gate/go.mod`), run `go test -race -count=1 ./...`.
3. **Update Java adapters together** (`paper`, `fabric`, `neoforge`, `velocity`), keeping
   `fabric/build.gradle.kts` and `neoforge/build.gradle.kts` on the same `minecraftVersion`.
4. **Update Pumpkin** (`PUMPKIN_VERSION` / `pumpkin-plugin-api`) if a matching release exists.
5. **Update live protocol bot** (`stonyperms-java/scripts/mc2641-smoke-bot.py` or successor) if MC
   protocol version number or login/configuration/play packet IDs changed.
6. **Update docs, web UI, and storefronts across all 3 repos:**
   - Edit `stonyperms-gate/web/{app.js,wiki-data.js}`, `README.md`, and `docs/{install,limitations}.md`.
   - Run `./scripts/generate-storefronts.sh` in all 3 repos.
   - Run `../stonyperms-java/scripts/sync-web-assets.sh`.
7. **Run Tier 1 + Tier 2 + Tier 3 verification** (Section 4).

---

## 4. Zero-Human-Testing Verification Pyramid

Never skip a tier when it applies. Use ephemeral loopback ports (`127.0.0.1` high ports) and temp
directories (`/tmp/sp-verify-*`) and always clean up processes and temp dirs afterward.

### Tier 1 — Mandatory on EVERY Update
Run across all touched repositories:

```bash
# stonyperms-gate
(cd ../stonyperms-gate && \
  ./scripts/git-version.sh && \
  (cd spec && sha256sum -c SHA256SUMS) && \
  ./scripts/generate-storefronts.sh --check && \
  node --check web/app.js && node --check web/wiki-data.js && node --check web/demo-data.js && \
  python3 -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  go vet ./... && \
  go test -race -count=1 ./...)

# stonyperms-java
(cd ../stonyperms-java && \
  ./scripts/git-version.sh && \
  (cd core/src/test/resources/spec && sha256sum -c SHA256SUMS) && \
  ./scripts/sync-web-assets.sh --check-upstream && \
  ./scripts/generate-storefronts.sh --check && \
  python3 -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  ./gradlew build check --no-daemon && \
  ./scripts/collect-release-assets.sh "$(./scripts/git-version.sh)" dist)

# stonyperms-pumpkin
(cd ../stonyperms-pumpkin && \
  ./scripts/git-version.sh && \
  (cd spec && sha256sum -c SHA256SUMS) && \
  ./scripts/generate-storefronts.sh --check && \
  python3 -m unittest discover -s scripts -p 'test_check_upstream.py' -v && \
  python3 scripts/check-upstream.py --dry-run && \
  shellcheck scripts/*.sh && \
  cargo fmt --all -- --check && \
  cargo clippy -p stonyperms-core -p stonyperms-pumpkin --all-targets --locked -- -D warnings && \
  cargo test --workspace --locked && \
  cargo build -p stonyperms-pumpkin --release --locked --target wasm32-wasip3)

# Cross-repo parity (must exit 0)
../stonyperms-gate/scripts/check-family-parity.sh
```

*(If `go` is unavailable locally on a workstation, run all non-Go checks locally and verify Go CI
passes on GitHub Actions immediately after push.)*

### Tier 2 — Real Headless Server Boot & Protocol Bot (Mandatory for ANY runtime/platform bump)
1. **Java stack:** `../stonyperms-java/scripts/live-smoke.sh --build <targets>` (`velocity`,
   `paper`, `fabric`, `neoforge`, or `all`).
   - Verifies real server startup, SQLite persistence across restart, auth tiers (`401`/`403`),
     `Idempotency-Key` replay + `409` conflict, embedded `StonyPermsWeb` live-save session, SSE
     delivery, cross-server write-back, and console commands.
   - Verifies real Minecraft protocol bot join, tablist/prefix display, formatted chat, `/sp`
     command reply, and clickable `open_url` web-editor link.
2. **Pumpkin stack:** `../stonyperms-pumpkin/scripts/smoke-test.sh --mode both` +
   `GATE_DIR=../stonyperms-gate ../stonyperms-pumpkin/scripts/interop-check.sh --require`.
3. **Gate proxy:** `go test -race -count=1 -run TestRealGateProxyPluginBootSmoke ./...` (plus real
   Gate ↔ Paper/Fabric/NeoForge/Pumpkin bridge boot if Gate or bridge contract changed).

### Tier 3 — Concurrency, Chaos & Third-Party Interop (Mandatory for MC line bumps, core adapter/cache/SSE/scheduler changes, or Paper/Folia/Quilt/NeoForge/Pumpkin major updates)
Run an automated headless verification covering:
1. **25-bot concurrent join/chat/command burst:**
   - Assert all 25 bots connect, receive prefixes, send formatted chat, and run `/sp` commands with
     zero server watchdog freezes (Paper attachment refresh must complete in `< 2s`, not `10s+`),
     zero `ConcurrentModificationException`, and zero off-thread world/entity access exceptions.
2. **Hub `SIGKILL` recovery chaos:**
   - Kill the running Velocity or Gate hub with `kill -9` while adapters are live and bots are
     connected; restart the hub (including testing with a fresh/lower revision DB), verify adapters
     log SSE reconnect, clear stale `ETag`/revision state, call `refreshAll()`, and resume live
     updates without manual reload.
3. **Popular third-party plugin/mod coexistence:**
   - **Paper / Folia:** `VaultUnlocked`, `PlaceholderAPI`, `EssentialsX`, `WorldEdit`, `WorldGuard`,
     `TAB` (verify Vault `Permission`/`Chat` hooks, PAPI placeholder expansion, and zero command or
     chat listener conflicts).
   - **Fabric / Quilt:** `fabric-api`, `fabric-permissions-api`, `WorldEdit`, `Spark`, `TAB`
     (verify `fabric-permissions-api` delegation to WorldEdit/Spark).
   - **NeoForge:** `WorldEdit`, `Spark`, `TAB` (with `permissionHandler = "stonyperms:handler"`).
   - **Pumpkin:** co-load an external WASM plugin (e.g. `SpeedControl.wasm`) alongside
     `stonyperms_pumpkin.wasm` to verify clean multi-plugin WASM isolation and permission checks.

---

## 5. Failure-Handling & Rollback Discipline

- **Fixable breaking API change in upstream:** Adapt our code cleanly, add a targeted unit test
  covering the new contract, pass Tiers 1–3, and record the lesson in Section 7.
- **Genuine upstream regression or missing ecosystem piece** (e.g., upstream server jar crashes on
  vanilla boot, Quilt Loader still provides an older `fabricloader`, ModDev/Loom does not yet
  support the new MC release):
  - **Never** ship a half-working hack, disable tests, or silence errors.
  - Leave `main` clean and green.
  - Comment on the open GitHub issue with the exact failing command, error snippet, and what
    upstream change is needed to unblock, then stop and report the blocker clearly.

---

## 6. Commit, Push & Issue Closure Protocol

1. Verify `git status` in all three repos has zero stray build outputs, temp files, or
   `__pycache__/`.
2. Re-run `python3 scripts/check-upstream.py --dry-run` in every updated repo and confirm the
   resolved upstream now prints `Up to date` (no remaining alert for that version).
3. Commit with concise, imperative messages and **NO AI commit trailers** (`Co-Authored-By`,
   `Generated by`, `Signed-off-by`, etc.) and **NO secrets/tokens**.
4. Push all updated repos (`git push origin main`).
5. Close each resolved `upstream-release` issue with evidence:
   ```bash
   gh issue close <number> -R andreisugu/<repo> --comment \
     "Updated to <version> in <commit-sha>. Verified with unit tests, live headless server smoke, and family parity checks."
   ```
6. **Coordinated versioned release (`vX.Y.Z`) — only when requested or ready to ship a release:**
   Tag all three repos together, verified before and after with:
   ```bash
   ./scripts/check-release-parity.sh --local vX.Y.Z
   # tag & push vX.Y.Z across stonyperms-gate, stonyperms-java, stonyperms-pumpkin
   ./scripts/check-release-parity.sh vX.Y.Z
   ```

---

## 7. Hard-Won Invariants & Pitfall Registry (Living Section)

Every item below was discovered by real live-server testing. **Do not regress any of these, and
append new entries whenever future upgrades uncover new pitfalls:**

1. **Paper `PermissionAttachment` O(N²) Watchdog Freeze:**
   Never call `attachment.setPermission(node, val)` in a loop for hundreds of nodes — Bukkit calls
   `recalculatePermissions()` on every single call (`O(N²)`), causing a `19s+` server freeze at 25
   concurrent players. Always batch updates into the backing map and call `recalculatePermissions()`
   **once** per player refresh (`PaperPermissionApplier`).
2. **Folia `api-version` Compatibility & Region Threads:**
   Keep `paper/src/main/resources/plugin.yml` `api-version` at the lowest compatible `26.x` value
   (`'26.1'`) whenever Folia trails Paper by a minor version so one jar loads cleanly on both Paper
   and Folia. Never use Bukkit's global scheduler on Folia — route player/attachment/chat/command
   mutations through `EntityScheduler`, global sweeps through `GlobalRegionScheduler`, and HTTP/SQL
   I/O through `AsyncScheduler`.
3. **Quilt Loader 2026 Architecture (No `quilt.mod.json`, No QSL/QFAPI):**
   QSL and Quilted Fabric API (QFAPI) were discontinued in late 2025 / early 2026. Quilt Loader runs
   standard Fabric mods + standard `fabric-api`. **Never add `quilt.mod.json`** to `:fabric` —
   Quilt's `scanZip` stops scanning as soon as it sees `quilt.mod.json`, causing it to ignore
   `fabric.mod.json` and its Loom `jars` (Jar-in-Jar) list. Keep `fabricloader` dependency floor
   conservative (`>=0.18.4`) and keep zero `net.fabricmc.*.impl` imports (`QuiltCompatibilityTest`).
4. **Hub Restart / ETag Generation / Revision Regression:**
   If a Gate or Velocity hub is `SIGKILL`'d and restarted (especially with an older/reset revision),
   adapters MUST NOT stay wedged on stale `If-None-Match` (`304 Not Modified`) or ignore lower
   revisions. Hubs include a boot/generation token in ETags, and adapters reset revision/ETag state
   and trigger `refreshAll()` on SSE reconnect (`SnapshotCache`, `StonyPermsEventStream`, Pumpkin
   `cache.rs` / `sse.rs`).
5. **Fabric & NeoForge Main-Thread Safety:**
   Never call `server.getAllLevels()`, player lookups, or command-tree resyncs from SSE or HTTP I/O
   threads — always dispatch back onto the server thread via `server.execute(...)`.
6. **Refresh Coalescing (`RefreshGate`):**
   If a new SSE invalidation arrives while a player snapshot refresh is already in flight, set
   `RETRY_REQUESTED` and re-run once the in-flight request completes rather than dropping the event.
7. **Pumpkin Chat Formatting & SemVer Build Metadata:**
   Translate legacy `&` color codes to `§` cleanly when formatting Pumpkin chat/prefixes (`chat.rs`
   / `events.rs`). When parsing Pumpkin versions like `0.3.1+26.4.1-26.70` or
   `0.3.0+26.4-26.70`, remember everything after `+` is SemVer build metadata (NOT a prerelease);
   only `-...` before `+` (like `0.1.0-dev+...`) is a prerelease. Pre-approve the exact WASM
   SHA-256 in `permission_cache.json` during automated host smoke tests.
8. **NeoForge Opt-In `IPermissionHandler`:**
   NeoForge defaults to `neoforge:default_handler` unless `permissionHandler = "stonyperms:handler"`
   is set in `config/neoforge-synced.toml`. Always assert this config in live smoke tests and
   document it clearly for operators.
9. **Upstream Watcher Reliability:**
   Keep `scripts/check-upstream.py` 100% Python 3 stdlib (zero pip dependencies), strictly
   unit-tested (`scripts/test_check_upstream.py`), and never commit `__pycache__/` or `*.pyc`.
   When a build file changes variable names or pin formats, update the parser in `check-upstream.py`
   and its unit tests in the same commit.
10. **Process Cleanup in Shell Scripts:**
    Never use `pkill -f <pattern>` inside a shell script/command whose own command line matches
    `<pattern>` (it will kill itself). Track explicit PIDs (`$!`) and clean up via `trap`.
