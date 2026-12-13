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

Use the same locally reviewed v1.88.0 source on both architectures. The workspace version must already match. Keep the measurement inputs and working directories private. For each architecture, the owner reviews the official manifest and exact Claude ELF and supplies the v4 policy source with an `external_claude` object. Its fields are `source_url`, `version`, `arch`, `size_bytes` and `sha256` (32 bytes as a JSON array). The URL is an exact `https://downloads.claude.ai/claude-code-releases/<version>/<platform>/claude` endpoint, with `linux-x64` for `x86_64` or `linux-arm64` for `aarch64`. Both architectures must use the same reviewed version and their own verified size and digest. There is no default Claude version. Only the approved seven files per architecture and `SHA256SUMS` go into the handoff.

1. Verify the [initial production root](#initial-production-root) before proceeding to presign review or target signing. On each architecture run `scripts/release.sh linux-assets --build-only --build-tool cargo` with `--target`, `--protected-version 1.88.0` and the independently supplied `--protected-root-pin`. The native build includes `duduclaw-isolation-policy`, `duduclaw-run-selftest`, `duduclaw-isolation-probe` and the offline `duduclaw-verify-protected-delivery`.
2. Run `duduclaw-isolation-policy prepare SOURCE ARTIFACTS MODEL CANDIDATE` on each architecture. Use the private preflight below to compare the prepared inputs. For each completed capture, run `duduclaw-isolation-policy verify POLICY ARTIFACTS TRANSCRIPT TRAMPOLINE` on the native architecture and save the exact stdout as `claude-policy-readback.json`. Use the captured policy, the actual bridge, forwarder and Claude ELF, and the measured trampoline. This command replays the evidence offline. Follow the private review process below before signing.
3. Run `scripts/release.sh linux-assets --skip-build --prepare-protected-target` on each architecture with the same version, root pin and source commit. Supply `--manifest-template`, `--runtime-artifacts-dir` (the private reviewed `runtime-vendor-claude` and captured `runtime-isolation-policy-v1`), `--policy-tool`, `--claude-transcript`, `--bootstrap-root`, `--bootstrap-root-signatures`, `--bundle-expires-at-unix`, `--source-commit` and a private `--output-dir`. The optional `--platform-artifacts-dir` selects reviewed copies that must match the built test and probe executables. Preparation writes the unsigned target manifest and target artifacts, native readback, transcript and build record. Prepare the joint private review, obtain the owner's approved SHA-256 independently, then use it for `scripts/sign-isolation-manifest.py --kind release` on both architectures. Supply each staged `target-manifest.json`, `target-artifacts/` and preparation directory as `--claude-evidence-dir`. The offline target signer returns the canonical manifest and detached signature JSON.
4. With the same frozen native binaries and runtime inputs, rerun the packager into a separate private candidates parent. Supply the returned manifest as `--manifest-template` and use `--signed-target-signatures` in place of `--prepare-protected-target`. Pass `--claude-presign-review` and `--claude-presign-review-sha256`. The returned manifest must match the staged artifact bytes. Each output directory is named `protected-linux-x86_64` or `protected-linux-aarch64`. The packager writes a bundle-specific authorization template. For `--kind bundle-authorization`, the offline root signers verify the exact `--bundle` and use the same independently approved presign review, source commit and root pin, plus that architecture's private transcript and readback. They return `<bundle>.authorization.json` and `<bundle>.authorization.json.signatures.json`. The official legacy signer supplies `<bundle>.minisig` with trusted comment `duduclaw v<VERSION> <BUNDLE_FILENAME>`. Keep the three sidecars beside the bundle.
5. On a fresh native snapshot of each architecture, verify the bootstrap digest and pin independently. Stage the exact bundle and its three sidecars and record the output of `duduclaw-bootstrap verify` as `bootstrap-verify.log`. Install those exact bytes and use the host's direct connection to the official URL to obtain and register Claude. Collect the readiness check in `service-readiness.log`, including its `registered Claude <version> <sha256> generation <generation>` readback. Record the results of `iso_root_e2e_claude_installed_shim_tool_transport` and `iso_root_e2e_claude_production_ingress_product_tool` in `claude-shim.log` and `claude-webchat.log`. The WebChat setup binds the verified generation and gateway, Claude and bridge digests. Record the nonce-linked task, chunks before completion and entitlement removal after a normal disable or retire. Save the removal proof as `entitlement-revoked.log`. Keep logs free of credentials and other private data.
6. In each candidate directory, write `postsign-acceptance.json` from the reviewed native results. Its keys are `schema_version` (1), `os` (`linux`), `native_arch`, `version`, `source_commit`, `bootstrap_sha256`, `bundle_sha256`, `generation_sha256` and `checks`. The checks object has `bootstrap_verify`, `service_readiness`, `claude_shim`, `claude_webchat` and `entitlement_revoked`, each with value `passed` following a successful native check. Use `aarch64` in filenames and JSON.
7. The release owner reviews both candidate directories and approves the exact SHA-256 of `release-review.json` over an independent channel. The JSON keys are `schema_version` (1), `version`, `source_commit`, `root_sha256`, `verifier_sha256`, `claude_presign_review_sha256` and `architectures`. Use the same presign review SHA-256 the owner approved before signing. The architectures object has `x86_64` and `aarch64`, each with `generation_sha256` and a `files` object mapping these filenames to SHA-256.
   - The bootstrap, bundle, their two `.sha256` files, and the bundle's three signature sidecars.
   - `claude-policy-readback.json` and `claude-mcp-transcript.json` as written by the packager.
   - `postsign-acceptance.json` and all five native evidence logs named above.
8. From the release source on Linux, run `scripts/release.sh protected-linux-handoff` with `--version 1.88.0`, `--source-commit`, `--root-pin`, `--review release-review.json`, `--review-sha256` (the independently approved digest), `--claude-presign-review`, `--claude-presign-review-sha256` (the independently approved presign digest), `--verifier`, `--candidates` and `--output-dir`. The tool checks both architectures' signatures and current validity with the reviewed compiled-pin verifier. It matches both signed manifests to the presign approval and replays the approved private captures against the signed generations and registered runtimes. The architectures must have separate boots, runs, nonces and provider and cleanup observations, and use the same reviewed Claude version. Vendor executable digests are rejected in release assets. It copies the verified public asset bytes into a new private handoff directory. Immediately before publication run the same command with `--check-only`. Use the exact checked files in the handoff and confirm the published asset digests against its `SHA256SUMS`.

This protected Linux handoff needs only the locally built or supplied bytes. It does not require a public tag, and the ordinary release and delivery gates still apply. Both native runs and the approved digest remain required for distribution.

### Initial production root

Obtain three distinct OpenSSH root public keys in the reviewed order and a separate hardware target public key. Keep all four public keys distinct, even when the credentials share a physical device.

| Role | Permitted key types | Required application |
| --- | --- | --- |
| Hardware root (at least one of the three roots) | SK-Ed25519 or SK-ECDSA P-256 | `ssh:duduclaw-root` |
| Software root | Ed25519 | None |
| Hardware target | SK-Ed25519 or SK-ECDSA P-256 | `ssh:duduclaw-target` |

The OpenSSH key types for these hardware credentials are `sk-ssh-ed25519@openssh.com` and `sk-ecdsa-sha2-nistp256@openssh.com`. Both require user presence and user verification when signing. An ordinary ECDSA key cannot fill a hardware role.

Initial root metadata has version 1, a 2-of-3 threshold, an explicit future Unix expiry and an empty revocation list. The threshold counts signatures from distinct root keys. It does not establish how many people or physical devices hold them. The root metadata version is separate from the product version.

```sh
python3 scripts/isolation-root-metadata.py prepare --version 1 \
  --root-key "$ROOT_ONE_PUB" --root-key "$ROOT_TWO_PUB" --root-key "$ROOT_THREE_PUB" \
  --target-key "$TARGET_PUB" --expires-at-unix "$ROOT_EXPIRES" \
  --output "$PRIVATE/root.unsigned.json"
```

The draft's displayed SHA-256 is a proposal. The designated operator checks the public keys and expiry and obtains the approved digest from the owner through the existing independent trust channel. The existing root signers use the reviewed offline ceremony and production root SSHSIG namespace to sign the exact canonical bytes and return only `root.json` and `root.json.signatures.json`. Use the independently received value as `APPROVED_ROOT_PIN`.

```sh
python3 scripts/isolation-root-metadata.py check-structure \
  --root "$PRIVATE/root.json" --signatures "$PRIVATE/root.json.signatures.json" \
  --approved-pin "$APPROVED_ROOT_PIN"

"$VERIFIER" --verify-initial-root "$PRIVATE/root.json" \
  "$PRIVATE/root.json.signatures.json" "$APPROVED_ROOT_PIN"
```

The first command checks canonical metadata, the approved digest and the signer envelopes. The second performs cryptographic verification with the existing reviewed Linux `duduclaw-verify-protected-delivery` binary built with the same production pin. The signer envelopes must use the production root namespace and SHA-512. For signatures made with a hardware key, the native verifier also checks presence and user-verification flags. A missing production pin, TEST build, invalid threshold or unavailable verifier stops the ceremony. Both commands are read-only checks of the public files.

Carry the same independent pin and verified public root pair into the two native protected builds. Then approve the joint private presign review, have the target signer sign the corresponding manifests, and have the root threshold authorize each exact assembled bundle. The existing legacy minisign signer supplies the detached bundle signature. Keep signing credentials, hardware handles and PINs with the designated signers.

### Private presign preflight

1. On each disposable native VM, use the same reviewed source as its candidate and build `cargo build --locked -p duduclaw-spawnd --features claude-presign --bin duduclaw-claude-presign` with the default debug profile. Keep this executable in private operator storage. Release checks refuse its binary marker.
2. Set up a root-owned, mode `0700` `/run/duduclaw-claude-presign`. Place the prepared v4 policy at `candidate.json` and the operator's reviewed pins at `input.json`, both mode `0600`. The pin file has `policy_sha256`, `external_claude` (the complete official descriptor), and `bridge`, `forwarder` and `trampoline` objects containing `size_bytes` and `sha256`. Encode each SHA-256 as an array of 32 bytes. Stage the measured `duduclaw-run` at the root and exactly `runtime-vendor-claude`, `duduclaw-mcp-bridge` and `duduclaw-egress-forwarder` under `runtime/`. The runtime directory and executables use mode `0755`. Keep credentials outside this tree.
3. As root, set `DUDUCLAW_ISO_DISPOSABLE=1` and run `duduclaw-claude-presign preflight`. It checks the disposable-host latch, native ELF architecture and digests, policy bindings, seccomp and the closed inventory on a detached read-only runtime mount.
4. To check egress on the same disposable VM, give the input JSON an `egress` object with the reviewed native daemon's `size_bytes` and `sha256`. Stage that root-owned, mode `0755` binary at `/usr/local/libexec/duduclaw-claude-presign-egress`. Load the repository's egress socket and service from `/run/systemd/system`, using the unmodified socket unit and substituting only the daemon path in the service. Use the dedicated local egress account and root-owned VM profile for the candidate's DNS name and profile ID. With those units active and no other controller, run `duduclaw-claude-presign egress-check`. It verifies the live systemd units and daemon measurement, authenticates kernel sender credentials on every reply, probes DNS, and registers and revokes an unused socket pair. Keep these results private.
5. On an operator-prepared disposable VM, the private `launch-check` runs under the fixed `duduclaw-claude-presign.service` supervisor. Its reviewed input also needs the native `supervisor` binary digest and size and a dedicated local `employee_uid`. It uses empty, separately provisioned Package H storage, an isolated transient unit, the same B1 mount checks and B2 handshake, and the authenticated egress controller. The supervisor writes the fixed prompt `Private launch check` to a pipe and closes the writer before starting the unit. It discards stdout and stderr. It checks the Claude process, bridge and socket before and after MCP initialization. Run this check without provider credentials or model access. It acquires no model lease and does not verify a model response. A successful check requires revocation, unit and UID cleanup, and H release. An unfinished run leaves a marker on the scratch volume for operator recovery. This check issues no MCP acceptance evidence. Keep target signing paused until both native architectures have an independently verified MCP capture.
6. A disposable VM with sshd can use the existing DuDuClaw denial probe. Review the probe's native digest and size in the `ssh_probe` input and use the root-owned runtime systemd template with its fixed private executable path. The probe verifies the dedicated local employee's actual SSH and forwarding denial. The operator's management connection remains separate.
7. The private `capture-check` uses that same measured supervisor with a fixed capture command. Its collector binds the live B2 run, Claude and bridge executable identities, read-only MCP configuration, post-exec socket handoff and model pipes. It stages evidence only after the actual tool nonce appears in the final successful model response. The provider authorization and remote revocation adapter remains pending, so the command currently refuses before launch. For the v1.88.0 protected fresh-install candidate, the release gate requires this same-run format and an independently approved presign review. The older format remains readable for historical use.

For Claude 2.1.346 the private collector uses `duduclaw-claude-mcp-private-v2`.
The signed policy must specify `delivery` as `claude_mcp_socket_v2` and omit
`inherited_fd`. The native verifier and packager independently reconstruct
the bridge configuration. Both architectures must use the same delivery
mode. Keep the process and socket evidence in the private transcript.

**Release hold.** A successful offline replay only verifies the evidence
format and its binding to the policy. Before requesting production target
signatures, require a live capture for each architecture. For V2, check
that the mounted bridge matches the signed digest and that the host has
finished delivering the sealed prompt before it publishes the run receipt.
Confirm the gateway received no stdin writer and the model received the
prompt exactly once. Verify that cancellation, a missing handoff, and a
replayed run receipt cannot activate a tool. Confirm that revoking the run
retires its receipt. Repeat with the signed files on a clean installation.

### Private presign review

Keep the two `protected-linux-<arch>` preparation directories under a private parent. Each contains the canonical `target-manifest.json`, `target-artifacts/`, `claude-native-build.json`, `claude-policy-readback.json` and `claude-mcp-transcript.json`. The policy and the actual target bytes must match the manifest. The build record identifies the source, architecture, trust lane, root pin and native verifier binary used for replay.

For each architecture, obtain the independently verifiable, redacted authorization, revocation and cleanup records from the actual capture. Put the original redacted observation bytes under `OBSERVATIONS/<arch>/{authorization,revocation,cleanup}.receipt`, and provide `OBSERVATIONS/<arch>.json` with the following fields. The operator and owner check the upstream provenance of the records through their approved channels.

| Field | Required contents |
| --- | --- |
| `domain` | `duduclaw-claude-presign-observations-v1` |
| `binding` | Exact `run`, `employee`, `uid`, `boot_id`, `policy_sha256` and `nonce_sha256` from the capture |
| `authorization` | `receipt_sha256`, `issued_at` and `expires_at` |
| `capture_at` | Unix time of the capture, inside the authorized window |
| `revocation` | `receipt_sha256` and `observed_at` of the verified remote revocation |
| `cleanup` | `receipt_sha256`, `observed_at`, `b2_exit`, `unit_inactive`, `cgroup_empty`, `uid_gid_absent`, `egress_revoked` and `storage_released` |

Use lowercase hexadecimal for digests and Unix seconds for times. Use the run and employee identifiers as 16-byte lowercase hex values. Keep receipt bytes, transcripts, private model text, keys and credentials outside the release assets. The offline tool checks receipt bytes, the same-run bindings, temporal order and both native manifests. A successful replay or displayed proposal digest grants no approval.

```sh
python3 scripts/claude-presign-review.py prepare \
  --prepared "$PREPARED" --observations "$OBSERVATIONS" --channel stable \
  --version 1.88.0 --source-commit "$SOURCE_COMMIT" --root-pin "$ROOT_PIN" \
  --review "$PRIVATE/claude-presign-review.json"

python3 scripts/claude-presign-review.py check \
  --prepared "$PREPARED" --observations "$OBSERVATIONS" --channel stable \
  --version 1.88.0 --source-commit "$SOURCE_COMMIT" --root-pin "$ROOT_PIN" \
  --review "$PRIVATE/claude-presign-review.json" --review-sha256 "$APPROVED_PRESIGN_SHA256"
```

The release owner reviews the actual observations, confirms the independent source and root pin, and sends the approved presign SHA-256 through a separate trusted channel. Enter that separately received value for `APPROVED_PRESIGN_SHA256`. Later signing commands use this value with `--claude-presign-review-sha256`, `--claude-presign-review`, `--source-commit` and `--protected-root-pin`. Both existing signing roles and the existing minisign signer keep their own original duties. The final release review is produced after both native postsign runs, and refers back to the already approved presign digest.

### Private TEST trust build

Use one new private work directory outside the repository per native architecture. On an unprivileged Linux build host with the existing toolchain, run the following with a native `TARGET` and unused `WORK` path.

```sh
python3 scripts/isolation-test-build.py --work "$WORK" --target "$TARGET" init
python3 scripts/isolation-test-build.py --work "$WORK" --target "$TARGET" build
```

The kit creates its own short-lived TEST root, target and minisign keys, and an offline license issuer. The keys remain in the private work directory, where `TEST-target` is the target signing key. Cargo outputs go under the owner-only `TEST-cargo-target` directory. The kit refuses conflicting files and linked build directories. Check the bootstrap's `--print-root-pin` for `TEST <pin>` and the gateway's `print-license-issuer` for `TEST-LICENSE <public key>`. The TEST root and bundle authorization use schema 2, the target manifest uses channel `test`, and the signing namespaces and minisign comment identify the TEST lane. The TEST lane uses disposable software Ed25519 keys and retains the distinct target role and the two-of-three threshold. The production lane retains schema 1, its hardware target and production key rules.

Use a dedicated, disposable native Linux VM without an existing DuDuClaw installation. The operator sets a root-owned, mode 0444 `/etc/duduclaw-TEST-disposable` containing one line `TEST <compiled-pin> <VM-machine-id>` from the selected TEST build and that VM. This is a host check on the already compiled TEST binary. There is no environment switch for root trust or license issuers. After obtaining the VM fingerprint using the TEST CLI, issue its short-lived local TEAM license using the same kit's `license HOST_FINGERPRINT` command. This writes `TEST-license.json` into the private directory. Keep its machine binding, expiry and signature checks enabled. TEST code does not contact the production licensing service.

Once actual private presign capture is available, the kit's `package MANIFEST_TEMPLATE PRIVATE_MEASUREMENT CLAUDE_TRANSCRIPT` command measures the exact policy/runtime inputs and assembles TEST-only signed assets under `TEST-output`. Use the v4 E6 policy and a manifest template with channel `test`. For 1.88.0, first run the kit's `prepare` command with the same positional inputs and `--source-commit`. Review the two private `TEST-prepared` outputs for the same disposable TEST root with `--channel test`. Then pass that independent review and digest, and the same source commit, to `package`. It keeps the vendor ELF out of the bundle. The VM stages the `-TEST.tar` and its signature sidecars for its corresponding TEST bootstrap. The folder, archive and trust metadata remain private. Do not substitute production inputs or pass TEST outputs to the formal signer or handoff.

The production authorization signer requires the actual `--bundle` for `--kind bundle-authorization`. It checks the same bytes against the authorization template and refuses TEST trust metadata and build markers before signing. Production Linux packaging and handoff also scan externally built inputs, including the actual gateway in the delivery bundle.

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
