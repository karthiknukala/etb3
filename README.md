# Evidential Toolbus

ETB coordinates verification tools through Datalog and checks their evidence with Cyberlogic. The SAL node checks a safety theorem and exports native SXML. The Yices node searches for an inductive invariant or a k-induction bound. The PVS node uses the same SXML and the search result to reconstruct, prove and replay the obligations. The coordinator combines the signed results into a certificate. [Coordinator rule](examples/federation/sal-coordinator.dl)

## Build and configure

From the project root, build the federation CLI with Rust, Cargo and `protoc`. The command writes `target/release/etb`. The release profile disables and strips debug information. The loopback demo runner uses Python 3 and an OpenSSL executable.

```sh
cargo build --release --locked --no-default-features --features federation --bin etb --target-dir target
```

Create a configuration directory from the project root, then fill in the paths for your SAL, Yices and PVS installations.

```sh
mkdir -p .etb
mkdir .etb/config && cp examples/config/*.json .etb/config/
```

- In the SAL config, set `well_formed` to `sal-wfc`, `exporter` to `salenv`, and `model_checker` to the checker for your model. The finite-state examples use `sal-smc`. ETB appends the source filename and theorem to `model_checker_arguments` and requires one unambiguous verdict. [Finite SAL config](examples/config/sal.json) · [SAL induction config](examples/config/sal-mcsat.json)
- In the search profile, set `yices_library` to the Yices shared library and `rules` to the Datalog program. Choose `pdr` or `k-induction` and `dpll` or `mcsat`. The profile controls blocking interpolation, predecessor projection, refinement and resource limits. `refinement` selects `none`, `sample` or `interpolate`. Interpolation requires the MCSAT solver and a Yices library built with that capability. [PDR](examples/config/pdr.json) · [k-induction](examples/config/k-induction.json) · [MCSAT](examples/config/pdr-mcsat.json)
- In the PVS config, specify the compatible PVS MCP server command, its environment and proof time limits. Use `strategy` as the default and `strategies` to override it by obligation name. ETB keeps the MCP process open across the replay workflow and uses PVS session IDs for proof commands. [PVS config](examples/config/pvs.json)

Relative path fields resolve from the file that declares them. The search templates' relative `rules` paths work in `.etb/config/`. If you put the configs elsewhere, adjust those paths. Use absolute paths for files named inside tool arguments and environment values. SAL, PVS, ICS and executable providers start child processes in separate working directories with the configured environment.

List files that affect the tool run in the SAL and PVS `components` arrays, including any native runtime binaries, bridge source, prelude or strategy files used by the configuration. ETB hashes the configured launch executables and the listed components. The search contract records the Yices library digest, search settings and full rule text. These commands let the verifier capture the pins from an approved installation.

```sh
target/release/etb describe-search .etb/config/pdr.json
target/release/etb identify-sal .etb/config/sal.json
target/release/etb identify-pvs .etb/config/pvs.json
```

## Run the SAL workflow

From the project root, select an available port range and supply the path to OpenSSL. The demo uses four consecutive loopback ports. The artifacts directory must be new.

```sh
python3 examples/federation/run-local.py \
  --etb target/release/etb --openssl /path/to/openssl \
  --network examples/federation/network.json --port 41051 \
  --sal .etb/config/sal.json --pvs .etb/config/pvs.json \
  --search-profile signal-pdr .etb/config/pdr.json --profile signal-pdr \
  --model examples/sal/sal_signal.sal --theorem no_early_signal \
  --artifacts signal-run
```

Repeat `--search-profile NAME FILE` to register additional profiles. The value given to `--profile` selects a registered name. The runner stops the nodes before checking the certificate and exercises rejection of altered source, policy, search settings, Datalog search rules and certificate bytes. It saves `workflow.cbor`, `trust.json` and `model.sxml` under `--artifacts`.

```sh
target/release/etb check-sal-workflow signal-run/workflow.cbor signal-run/trust.json \
  examples/sal/sal_signal.sal no_early_signal signal-pdr
```

The checker takes the exact SAL source, whose filename stem supplies the context name, plus the theorem and the registered search profile name. It reconstructs the obligations, checks the authorization and Datalog derivations, and verifies the Cyberlogic proof over the signed evidence. It uses attestations from SAL for the source verdict and from PVS for native proof replay. For independent verification, obtain `trust.json` from the verifier's approved keys, policies, programs and tool pins. Fresh runs have their own keys, signatures, timestamps and replay paths. [Recorded certificates and replay commands](../toolbus-sal-demo/README.md)

## Run locally

Export the source to SXML, or use a native SXML export supplied with the examples. `verify` takes a search profile file and an SXML model. Its JSON report distinguishes a proof candidate, a validated counterexample and an unknown result. Add `--pvs PVS_CONFIG WORKSPACE` to replay a candidate in PVS and inspect `pvs_replay.verified` in the report. Add `--events` to emit search events on stderr.

```sh
target/release/etb sal-export .etb/config/sal.json \
  examples/sal/sal_signal.sal no_early_signal signal.sxml
target/release/etb verify .etb/config/pdr.json signal.sxml \
  --pvs .etb/config/pvs.json .etb/proofs
```

The importer accepts one unparameterized SAL base module and one `G(state predicate)` theorem. It supports Boolean, integer, natural and real variables, integer subranges, polynomial arithmetic, initial assignments and guarded transitions. Initialization and the theorem use state variables. Guards may refer to inputs, and an omitted state assignment preserves its value. Concrete counterexample validation covers Boolean and checked integer values. [SAL models and SXML exports](examples/sal/)

## Desktop workbench

The optional `desktop` feature builds a native Rust interface with GPUI. Configure the Yices path in `.etb/config/pdr.json` as described above. The workbench uses the same `etb verify` command as the CLI.

```sh
CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked --features desktop --bins
target/debug/etb-workbench .etb/runs target/debug/etb \
  .etb/config/pdr.json examples/sal/sal_signal.sxml
```

Append a PVS configuration path such as `.etb/config/pvs.json` to replay proof candidates. To build a CLI that also supports federation, use `--features desktop,federation`.

Edit **SAL SXML** and **Datalog rules**, then choose **Run verification**. Each run saves its own input snapshots, search profile, event log and JSON report under the run directory. The original files stay unchanged. **Cancel search** requests cooperative cancellation.

Use the slider or arrow buttons to inspect a step. **Follow latest** resumes tracking new events. Expand frames, queries, solver answers and Datalog facts to see their contents. **Result & replay** shows the report, diagnostics and run path.

## Configure federation nodes

`etb serve NODE_CONFIG` reads a JSON node configuration. The loopback runner creates temporary node configurations from its network manifest. Use the node configuration fields below when running nodes directly. [Loopback manifest](examples/federation/network.json) · [Node configuration schema](src/federation.rs)

| Fields | Purpose |
| --- | --- |
| `listen`, `tls_cert`, `tls_key`, `client_ca` | Listen address, node TLS certificate and key, and trusted client CA |
| `signing_key`, `database`, `program` | Path to a raw 32-byte Ed25519 signing seed, SQLite store and Datalog program |
| `policy`, `exports`, `request_inputs` | Cyberlogic policy, exported predicates and the exact input arities for exports that consume a synthetic `request` fact |
| `peers`, `routes`, `providers` | Peer endpoints and keys, remote predicate routes and local tool bindings |
| `tabled_exports`, `artifact_readers`, `limits` | Tabled relations, principals permitted to fetch artifacts, and node budgets |

A peer has an HTTPS `endpoint`, a `principal` as a 32-byte JSON array and a `server_ca` path. A route maps a local predicate to a named `peer`, its exported `predicate` and the number of bound `inputs`. `etb principal SIGNING_KEY` prints the public key as hex for use in a `may_query` policy atom. Query deadlines and hop limits must be compatible across nodes. [Authorization implementation](src/federation.rs)

Use `etb query NODE_CONFIG PEER RELATION [PREFIX...]` to read the signed event stream. For a direct safety query, use a client configuration with a peer entry for the coordinator and a key authorized by its policy. Pass the coordinator's entry relation and registered profile name. Providing `--certificate` produces the checked certificate. Providing `--sxml` alongside it writes the exact SXML carried in the evidence.

```sh
target/release/etb federated-sal-verify client.json coordinator sal_analysis \
  examples/sal/sal_signal.sal no_early_signal signal-pdr \
  --certificate workflow.cbor trust.json --sxml signal.sxml
```

The trust file's four authorities each pin a public key, full Datalog program text and Cyberlogic policy. Its stage bindings identify the coordinator route, the remote export, and the provider relation. Its other fields pin the coordinator entry relation, the approved search contracts, and the fingerprints printed by `identify-sal` and `identify-pvs`. [Example trust file](../toolbus-sal-demo/signal-pdr/trust.json)

For cross-node recursion, list the eligible positive Datalog exports in `tabled_exports` and configure the dependency routes. A stratified consumer can apply negation and aggregation to completed table results. The coordinator runs demand tables to a fixed point. An empty cycle completes with zero answers. An unavailable peer or exhausted distributed budget yields `Incomplete`. Tabled evaluation covers Datalog rules and remote tabled calls.

```sh
python3 examples/federation/run-local.py \
  --etb target/release/etb --openssl /path/to/openssl \
  --network examples/federation/network.json --port 41061 --tables-only
```

## Bind a tool to a predicate

The names in `providers` are Datalog predicate names. Bind each to one local provider or configure a remote route for it in `routes`. In Rust, implement `datalog::Provider` to integrate directly with the evaluator. [Provider trait](src/datalog.rs)

| `kind` | Binding fields | Bound inputs | Output columns |
| --- | --- | --- | --- |
| `sal` | `configuration` | Context, theorem, SAL source | SXML |
| `yices` | `profiles`, `max_evidence_bytes` | Profile name, SXML | Search conclusion |
| `pvs` | `configuration`, `workspace` | SXML, search conclusion | Replay report, receipt digest |
| `ics` | `configuration` | ICS script text | Status, transcript report |
| `executable` | `configuration` | Configured input columns | Configured output columns |
| `probability` | `program`, `max_steps`, `max_worlds` | Query relation | Encoded result tuple, marginal probability |

An executable provider reads one JSON object from stdin, such as `{"relation":"translate","inputs":["argument"]}`, and writes one JSON object to stdout, such as `{"rows":[["result"]]}`. Return only the output columns. Use an empty `rows` list to return zero answers and stderr for diagnostics. ETB enforces the configured input and output arities and the time and output budgets. Executable and ICS results can participate in signed Datalog queries. The safety certificate checker validates the SAL, Yices and PVS evidence types. `check-probability` verifies a probability attestation against an expected public key and independently replays the calculation. [Executable config](examples/config/executable.json) · [ICS config](examples/config/ics.json) · [ICS script](examples/linear.ics)

## Negation, aggregates and probabilities

Datalog supports stratified `not`, grouped `count`, `sum`, `min`, `max` and `avg` aggregates, and numeric comparisons. A separate probability query evaluates independent annotated facts over bounded possible worlds, preserving shared dependencies across alternative derivations. The examples find missing proofs, summarize tool timings, estimate workflow availability and query completed recursive tables across nodes. [Syntax, semantics and demonstrations](examples/datalog/README.md)

```sh
python3 examples/datalog/run-demo.py --etb target/release/etb
target/release/etb datalog examples/datalog/release_gate.dl missing 100000
target/release/etb probability examples/datalog/availability.dl capacity 100000 16
```

## Exercise the engines

```sh
target/release/etb datalog examples/reachability.dl path 10000
target/release/etb prove examples/authorization.json authorization.cbor 10000 32
target/release/etb check-proof examples/authorization.json authorization.cbor
target/release/etb emit-pvs examples/higher-order.json
target/release/etb elaborate-pvs examples/higher-order.json .etb/config/pvs.json .etb/elaboration
```

Run `target/release/etb --help` for the CLI argument reference.
