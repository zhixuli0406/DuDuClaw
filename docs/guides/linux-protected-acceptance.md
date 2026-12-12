# Linux protected mode: acceptance runbook (planned for a later release)

[繁體中文](zh-TW/linux-protected-acceptance.md) · [日本語](ja-JP/linux-protected-acceptance.md)

> **Status: planned for a later release, not available in the current release.** The per-employee Linux isolation this runbook accepts cannot be installed on a customer host in the current release. The protected service still installs, updates and runs employees as in v1.80.

This runbook is for release maintainers. It lists what you need, which commands to run, and how to read the results for the native Linux isolation acceptance planned for a later release: Personal and Shared employees, connectors, and the Package H tools.

> **These harnesses cannot get past setup yet.** `connectors-acceptance.sh`, `package-h-acceptance.sh` and the `iso_personal_chain` / `iso_package_h_chain` tests need the isolation components (spawnd, egress, the separate updater) installed and running. `duduclaw service install --protected-linux` does not install them; it installs only the single-binary protected gateway (see [Single-binary protected service](linux-protected-service.md#single-binary-protected-service-current-releases)). Until the isolation fresh bootstrap lands (planned for a later release), expect every run to stop during setup. That outcome is not an acceptance result for the employee, connector or Package H features.

> **Every step below is destructive.** The harnesses install the protected service, create system accounts, write under `/var/lib/duduclaw*`, `/opt`, `/etc`, change `/etc/hosts`, install a throw-away CA and remove all of it afterwards. Use a disposable VM. They refuse to run unless `DUDUCLAW_ISO_DISPOSABLE=1` is set, and refuse when a DuDuClaw installation exists that they did not create. They never use your own `~/.duduclaw` or your own Claude / agy login: `HOME` and `DUDUCLAW_HOME` of the operator CLI point into a private temp directory.

## What is covered

| Part | Tool | Covers |
|---|---|---|
| G1 | `cargo test -p duduclaw-cli` (unit test, any Linux builder, no root) | Every catalog tool (263) through the real issuer and the real connector factory for one Personal and one Shared employee: route, required grants, eligibility per employee kind, no missing factory |
| G3 | `scripts/live-test/linux-protected/connectors-acceptance.sh` | Matrix 1–15: Personal bindings, revocation, restart, setup-required, provider smoke tests |
| G2 | `iso_personal_chain` test binary (root) | Personal: request → approval → allocation → run with the owner's connector → tombstone (stops the live run) → restore (same uid) → adoption after a spawnd state reset (new uid, old token refused) → purge + retire (label free, new id and uid). Shared: tombstone → restore |
| H15 | `scripts/live-test/linux-protected/package-h-acceptance.sh` + `iso_package_h_chain` test binary (root) | Matrix 16–27: host facts, brokered file tools, public-web tools and their refusals, in-run helpers (timeout ≥ 305 s projection, cancel), fixture skill hub and hostile archives, spawn tools under D8, the recording gate, readiness reasons |

## v1.88.0 fresh Claude candidate

Run the release checks on separate disposable native x86_64 and arm64 hosts. Use `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` for the respective `--target` values. Each requires a TEAM licence, the reviewed architecture-specific Claude ELF, and an approved Claude login and model in the isolated employee environment.

Use the same locally reviewed v1.88.0 source on both architectures. The workspace version must already match. Keep the working directories private until the release owner approves the final files.

1. On each architecture run `scripts/release.sh linux-assets --build-only --build-tool cargo` with `--target`, `--protected-version 1.88.0` and the independently supplied `--protected-root-pin`. The native build includes `duduclaw-isolation-policy`, `duduclaw-run-selftest`, `duduclaw-isolation-probe` and the offline `duduclaw-verify-protected-delivery`.
2. Run `duduclaw-isolation-policy prepare SOURCE ARTIFACTS MODEL CANDIDATE`. On the disposable signing-preparation VM, run `duduclaw-isolation-policy collect CANDIDATE ARTIFACTS TRAMPOLINE OUTPUT_DIR SOCKET_FD CLAUDE_PID BRIDGE_PID` as root with `DUDUCLAW_ISO_DISPOSABLE=1`. The operator provisions the approved isolated launch, runtime login and model. The collector requires the live trampoline, Claude and bridge processes, the read-only MCP projection and the inherited host socket. Prompt the approved model to call `mcp__duduclaw__release_acceptance_nonce` and retain the measured `transcript.json` and candidate policy.
3. Run `scripts/release.sh linux-assets --skip-build --prepare-protected-target` with the target/version/pin and a private `--output-dir`. Supply `--manifest-template`, `--runtime-artifacts-dir` (the reviewed `runtime-vendor-claude` and `runtime-isolation-policy-v1`), `--policy-tool`, `--claude-transcript`, `--bootstrap-root`, `--bootstrap-root-signatures` and `--bundle-expires-at-unix`. The optional `--platform-artifacts-dir` selects reviewed copies of the two helper executables. Give the offline target signer the resulting `target-manifest.json` and `target-artifacts/`. The signer returns the canonical signed manifest and its detached signatures JSON.
4. With the same frozen native binaries and runtime inputs, rerun the packager into a separate private candidates parent. Supply the returned manifest as `--manifest-template` and use `--signed-target-signatures` in place of `--prepare-protected-target`. The returned manifest must match the staged artifact bytes. Each output directory is named `protected-linux-x86_64` or `protected-linux-aarch64`. The packager writes a bundle-specific authorization template. The offline root signers return `<bundle>.authorization.json` and `<bundle>.authorization.json.signatures.json`. The official legacy signer supplies `<bundle>.minisig` with trusted comment `duduclaw v<VERSION> <BUNDLE_FILENAME>`. Keep the three sidecars beside the bundle.
5. On a fresh native snapshot of each architecture, verify the bootstrap digest and pin independently. Stage the exact bundle and its three sidecars and record the output of `duduclaw-bootstrap verify` as `bootstrap-verify.log`. Install those exact bytes and collect the readiness check in `service-readiness.log`. Record the results of `iso_root_e2e_claude_installed_shim_tool_transport` and `iso_root_e2e_claude_production_ingress_product_tool` in `claude-shim.log` and `claude-webchat.log`. The WebChat setup binds the verified generation and gateway, Claude and bridge digests. Record the nonce-linked task, chunks before completion and entitlement removal after a normal disable or retire. Save the removal proof as `entitlement-revoked.log`. Keep logs free of credentials and other private data.
6. In each candidate directory, write `postsign-acceptance.json` from the reviewed native results. Its keys are `schema_version` (1), `os` (`linux`), `native_arch`, `version`, `source_commit`, `bootstrap_sha256`, `bundle_sha256`, `generation_sha256` and `checks`. The checks object has `bootstrap_verify`, `service_readiness`, `claude_shim`, `claude_webchat` and `entitlement_revoked`, each with value `passed` following a successful native check. Use `aarch64` in filenames and JSON.
7. The release owner reviews both candidate directories and approves the exact SHA-256 of `release-review.json` over an independent channel. The JSON keys are `schema_version` (1), `version`, `source_commit`, `root_sha256`, `verifier_sha256` and `architectures`. The latter has `x86_64` and `aarch64`, each with `generation_sha256` and a `files` object mapping these filenames to SHA-256.
   - The bootstrap, bundle, their two `.sha256` files, and the bundle's three signature sidecars.
   - `claude-policy-readback.json` and `claude-mcp-transcript.json` as written by the packager.
   - `postsign-acceptance.json` and all five native evidence logs named above.
8. From the release source on Linux, run `scripts/release.sh protected-linux-handoff` with `--version 1.88.0`, `--source-commit`, `--root-pin`, `--review release-review.json`, `--review-sha256` (the independently approved digest), `--verifier`, `--candidates` and `--output-dir`. The tool checks both architectures' signatures and current validity with the reviewed compiled-pin verifier. It checks the evidence against the actual signed generation and copies the verified public asset bytes into a new private handoff directory. Immediately before publication run the same command with `--check-only`. Use the exact checked files in the handoff and confirm the published asset digests against its `SHA256SUMS`.

This protected Linux handoff needs only the locally built or supplied bytes. It does not require a public tag, and the ordinary release and delivery gates still apply. Both native runs and the approved digest remain required for distribution.

## Prerequisites

**Hosts.** One disposable VM per distribution: Ubuntu 22.04, Ubuntu 24.04, Debian 12. Root access, systemd as PID 1, unified cgroup v2, not a container. Packages: `python3` (≥ 3.10), `util-linux` (`setpriv`), `passwd`, `openssl`, `ca-certificates`, `coreutils`, `procps`. About 2 GB free under `/var` and `/opt`.

**Builds.** A candidate `duduclaw` binary that you verified yourself, and the two chain test binaries built from the same commit:

```sh
cargo test -p duduclaw-gateway --test iso_package_h_chain --no-run   # prints .../deps/iso_package_h_chain-<hash>
cargo test -p duduclaw-gateway --test iso_personal_chain --no-run    # prints .../deps/iso_personal_chain-<hash>
mkdir -p /abs/tests && cp <printed paths> /abs/tests/   # then rename to iso_package_h_chain / iso_personal_chain
```

**Tool driver.** No dashboard RPC runs an employee tool, so every live tool call goes through an executable you provide (`DUDUCLAW_ISO_TOOL_DRIVER`). Its contract is in `scripts/live-test/linux-protected/README.md` ("Tool driver contract"); H15 adds `seed` and `cancel`. Without it those checks are `SKIP`.

**Signed helper runtimes** (H21/H22): the release publication must carry the program / code-map / office helper runtimes; otherwise spawnd does not advertise `helper_calls` and the helper checks refuse by design.

**Fixture origin and hub** (H19/H20, H23/H24): a **global** IP address on the host (`--fixture-ip`). Protected web access only reaches public addresses, so a private-LAN address (e.g. 192.168.x.x) is refused by design and those checks `SKIP`. The harness serves `fixtures/public_origin.py` on that address with a throw-away CA and `/etc/hosts` entries for `h15.fixture-duduclaw.net`, `rebind.fixture-duduclaw.net` (→ 127.0.0.1) and `clawhub.ai`. This only works if the product's DNS and TLS stack honour `/etc/hosts` and the system trust store; if they do not, H19/H23 fail with a DNS/TLS error and you need a real public fixture host instead (`DUDUCLAW_ISO_PUBLIC_ORIGIN`).

**Second Admin** (G2 restore, purge, retire): the restore and early-purge approval rule needs an Admin who has been eligible for at least 7 days, or a host whose admin log is that old. On a fresh host these steps are `SKIP` with the reason. To cover them, keep a long-lived disposable host and put the second Admin's session state in `DUDUCLAW_ISO_STATE_DIR/admin2.json`.

**Provider test accounts the owner must supply** (G3 items 1, 3, 7–9, 14, 15; none are needed for G1, G2 or H15):

| Provider | What | Variable |
|---|---|---|
| Google | Workspace test tenant: two users with personal OAuth (Personal), Home OAuth, delegate / service account | `DUDUCLAW_ISO_GOOGLE_ALICE=1`, `DUDUCLAW_ISO_GOOGLE_HOME=1` |
| Notion | Workspace credential | `DUDUCLAW_ISO_NOTION=1` |
| GitHub | Test org / repo credential | `DUDUCLAW_ISO_GITHUB=1` |
| LINE | Bot channel token (also Discord / Telegram) | `DUDUCLAW_ISO_LINE_TOKEN` (`_DISCORD_TOKEN`, `_TELEGRAM_TOKEN`) |
| Odoo | Disposable instance + API key | `DUDUCLAW_ISO_ODOO_URL` (+ `_DB`, `_USER`, `_KEY`) |
| Database source | Read-only Postgres / MySQL user and one table | `DUDUCLAW_ISO_PG_DSN_RO` + `_PG_TABLE`, `DUDUCLAW_ISO_MYSQL_DSN_RO` + `_MYSQL_TABLE` |
| Search | Search provider key | `DUDUCLAW_ISO_SEARCH_API_KEY` |

Connect the OAuth accounts with `connectors-acceptance.sh --pause-after-setup`. Never put real tokens in shared shell history: pass them with `sudo env VAR=… script`.

## Commands

1. **G1** (Linux builder, not root):

   ```sh
   cargo test -p duduclaw-cli g1_real_issuer_and_factory -- --nocapture
   ```

2. **G3** (each distribution):

   ```sh
   sudo env DUDUCLAW_ISO_DISPOSABLE=1 DUDUCLAW_ISO_TOOL_DRIVER=/abs/driver \
     bash scripts/live-test/linux-protected/connectors-acceptance.sh \
     --candidate /abs/candidate-dir --out /abs/evidence/g3-ubuntu2204
   ```

3. **H15 + G2** (each distribution; one script runs both chains):

   ```sh
   sudo env DUDUCLAW_ISO_DISPOSABLE=1 DUDUCLAW_ISO_TOOL_DRIVER=/abs/driver \
     bash scripts/live-test/linux-protected/package-h-acceptance.sh \
     --candidate /abs/candidate-dir --tests-dir /abs/tests --out /abs/evidence/h15-ubuntu2204 \
     [--fixture-ip <global address of this host>] [--allow-spawnd-reset]
   ```

   `--allow-spawnd-reset` lets G2 move `/var/lib/duduclaw-spawnd` aside to prove adoption; every employee on the host loses its root allocation, so run it only where nothing else matters. `--only h15` or `--only g2` runs one chain. `--keep` keeps the install for investigation; `--reset` removes a previous run.

4. **spawnd and helper root tests** (unchanged, each distribution): `DUDUCLAW_ISO_DISPOSABLE=1 cargo test -p duduclaw-spawnd -- --ignored iso_root_ --test-threads=1`, plus the recording root tests in `crates/duduclaw-execution/tests/recording_root.rs` (`ISO_ROOT_CHROMIUM`).

## Reading the results

- Every check prints one line: `PASS`, `FAIL` or `SKIP`, an id and a detail. Ids from the chain binaries are prefixed `H15:` or `G2:` (for example `G2:G2-05a`). The script ends with a table and the counts.
- Exit status `1` means at least one `FAIL` or an interrupted run. Exit `0` can still contain `SKIP` lines: **read them**. A `SKIP` always names what was missing (driver, fixture address, second Admin, permission to reset spawnd). It never counts as a pass.
- A `FAIL` that says "… is not implemented in this build (F6c / F6g / F6l / F6 §3.8 / F6 §3.9)" means the RPC for restore, adoption, purge or retire is not in the candidate yet. That is a real gap, not a host problem.
- `OUT/facts.tsv` records the host facts per run: distribution, kernel, systemd, Landlock ABI, LSMs, spawnd feature bits (`work_broker`, `helper_calls`, `helper_recording`) and whether a recording probe ran. Keep it with the evidence for each of the three distributions. Ubuntu 22.04 and Debian 12 have Landlock ABI < 4 (no TCP port pinning; documented residual).
- `OUT/<binary>.log` is the full test output; `OUT/evidence/` holds RPC replies (no tokens), driver replies and fixture hit logs; `journal.log` holds all `duduclaw*` units.
- The final `PASS cleanup` line means the install, units, accounts, fixture CA and hosts entries are gone. `FAIL cleanup` keeps the staging directory for a later `--reset`.

**Release decision.** Ship only when G1 passes on the Linux builder, and the † items of G3 plus every H15 and G2 check either pass or have a documented, accepted `SKIP` on all three distributions. Expected `SKIP`s on a fresh host: G2 restore / purge / retire (approval rule), and H26 when no recording runtime is published. The recording gate must stay closed (`H16-recording` PASS) until the recording probe has passed on every distribution.
