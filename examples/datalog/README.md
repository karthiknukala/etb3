# Datalog decision examples

Run these examples from the project root with the federation CLI built by the project guide. The data is illustrative. The proof ledger records which obligations have native proofs. The probability example models operational availability. [Build instructions](../../README.md)

## Find missing proof obligations

The ledger lists three obligations for each model. `counter` has all three proofs. `controller` has initiation and safety proofs, leaving consecution outstanding. Negation runs after the proof relations reach their fixed point.

```datalog
missing(?model, ?obligation) :-
    obligation(?model, ?obligation), not proved(?model, ?obligation).
blocked(?model) :- missing(?model, ?obligation).
release_ready(?model) :- model(?model), not blocked(?model).
```

```sh
target/release/etb datalog examples/datalog/release_gate.dl missing 100000
target/release/etb datalog examples/datalog/release_gate.dl release_ready 100000
```

The first query returns `controller, consecution`. The second returns `counter`. These rules give a release policy a concrete list of unfinished proof work. [Program](release_gate.dl)

All variables in `not predicate(...)` must be bound by earlier positive literals. Dependencies through negation must point to lower strata. A negative cycle is rejected. Provider calls must complete successfully before absence can be used. Budget exhaustion produces no derived answers from the incomplete evaluation.

## Summarize tool performance

```datalog
metrics(?tool, count<?run>, sum<?ms>, min<?ms>, max<?ms>, avg<?ms>) :-
    completed(?tool, ?run, ?ms).
slow_tool(?tool) :- metrics(?tool, ?n, ?sum, ?min, ?max, ?avg), gt(?avg, 50).
```

```sh
target/release/etb datalog examples/datalog/tool_metrics.dl metrics 100000
target/release/etb datalog examples/datalog/tool_metrics.dl slow_tool 100000
```

| Tool | Runs | Total ms | Min ms | Max ms | Mean ms |
| --- | --- | --- | --- | --- | --- |
| Yices | 3 | 60 | 10 | 40 | 20 |
| PVS | 2 | 120 | 30 | 90 | 60 |

`slow_tool` returns `pvs`. The summary lets an orchestration policy identify where proof time is going and tune execution budgets. [Program](tool_metrics.dl)

Head arguments outside an aggregate define the group. Aggregate inputs use distinct full body substitutions. Two separate runs with the same duration both contribute to the sum. Duplicate facts or alternate derivations of the same substitution contribute once. Use a projection relation to count distinct projected values. `count<>` counts substitutions without selecting a value. A global empty group has count and sum zero. Min, max and average emit no row for an empty group. A grouped query emits rows for groups encountered in its body.

Aggregation requires a completed lower stratum, and cycles through aggregates are rejected. Sum, min, max and average use finite binary64 numbers. Comparisons `lt`, `le`, `gt` and `ge` take bound numeric arguments. `eq` and `ne` compare bound string values.

## Estimate workflow availability with shared failures

Four independent facts describe a shared host, Yices, PVS and SAL. The SMT proof plan needs the host, Yices and PVS. The model-checking plan needs the same host and SAL.

```datalog
0.9::online(shared_host).
0.8::online(yices).
0.7::online(pvs).
0.6::online(sal).
plan_available(smt_proof) :- online(shared_host), online(yices), online(pvs).
plan_available(model_check) :- online(shared_host), online(sal).
service_available() :- plan_available(?plan).
service_unavailable() :- not service_available().
capacity(count<?plan>) :- plan_available(?plan).
```

```sh
target/release/etb probability examples/datalog/availability.dl plan_available 100000 16
target/release/etb probability examples/datalog/availability.dl service_available 100000 16
target/release/etb probability examples/datalog/availability.dl service_unavailable 100000 16
target/release/etb probability examples/datalog/availability.dl capacity 100000 16
```

| Query | Result | Probability |
| --- | --- | --- |
| `plan_available` | SMT proof plan | 50.40% |
| `plan_available` | Model-checking plan | 54.00% |
| `service_available` | At least one plan | 74.16% |
| `service_unavailable` | Neither plan | 25.84% |
| `capacity` | Zero plans | 25.84% |
| `capacity` | One plan | 43.92% |
| `capacity` | Two plans | 30.24% |

The result follows `0.9 × (1 − (1 − 0.8 × 0.7) × (1 − 0.6))`. The host is a single event reused by both plans. This quantifies the benefit of adding SAL while preserving the dependence on the shared host. [Program](availability.dl)

An annotation `p::fact(...)` defines one independent Bernoulli event with probability in `[0,1]`. Annotations accept ground facts. Share the same named fact in multiple rules to express dependence. Duplicate annotated facts are rejected. Deterministic rules, recursion, stratified negation and aggregates are evaluated inside each possible world. The output is a marginal probability for each tuple that occurs in at least one supported world. Probability mass is accumulated with binary64 arithmetic.

`MAX_STEPS` is the total inference budget across all worlds. `MAX_WORLDS` bounds exhaustive enumeration. Four uncertain facts require 16 worlds. Exceeding either bound returns an error before any marginal report is emitted. Zero and one annotations have fixed outcomes. Probability inference over operational events yields planning estimates. SAL and PVS evidence establishes the safety claims in the verification workflow.

## Query completed recursive tables across nodes

```sh
python3 examples/federation/run-local.py \
  --etb target/release/etb --openssl /path/to/openssl \
  --network examples/federation/network.json --port 41061 --tables-only
```

The coordinator and solver compute recursive paths across two nodes. A third node consumes the completed result, counts four reachable destinations from `a`, and derives that `z` is unreachable. It also calls a configured probability provider and selects `low_availability` because 74.16% is below the policy threshold of 80%. The runner then stops a peer and checks that the absence query returns `Incomplete` with zero answers. [Consumer rules](../federation/tabled-consumer.dl)

Recursive table rounds use positive rules. Put negation and aggregation in a consumer whose normal route requests the completed table. The provider contract requires every successful call to return the complete relation for its bound inputs. A provider implements `complete()` as false when its rows are a partial fixed point. This protects absence and aggregation from partial table rounds.

A probability provider is bound by its Datalog name in the node configuration. Its program path resolves relative to that configuration.

```json
{
  "providers": {
    "estimate": {
      "kind": "probability",
      "program": "availability.dl",
      "max_steps": 100000,
      "max_worlds": 16
    }
  }
}
```

The provider takes one input, the query relation. It returns two output columns, a JSON encoding of the result tuple and its probability. The signed query includes a probability attestation with the program text, its report and replay budgets. Save the `Tool.evidence` value from the reply to a file to verify it against the expected authority key and replay its probability calculation independently.

```sh
target/release/etb check-probability probability-evidence.json "$SIGNER_PUBLIC_KEY" 100000 16
```

The checker enforces the verifier's replay limits, checks the signature, binds the source and report, and recomputes all marginals. The federation demo also checks rejection of a changed report and a different signer.

Negation and aggregate provenance records the rule, contributing facts, absent ground facts, aggregate values and digests of the completed relations. These observations travel in signed query replies. The standalone SAL safety certificate checker currently verifies positive Horn workflow derivations and native SAL/Yices/PVS evidence. Its lowering rejects a negated or aggregated workflow derivation that needs completed-relation evidence.

## Reproduce all local results

```sh
python3 examples/datalog/run-demo.py --etb target/release/etb
```

This checks the expected ledger, timings, availability and capacity distribution and prints the complete reports. [Demo runner](run-demo.py) · [Recorded local results](results.json) · [Recorded federation results](federation-results.json)
