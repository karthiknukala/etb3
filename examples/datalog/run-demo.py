"""Check the Datalog demonstrations using the built CLI."""
import argparse
import json
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--etb", type=Path, required=True)
    args = parser.parse_args()
    etb = args.etb.resolve(strict=True)
    here = Path(__file__).resolve().parent

    def run(command, program, relation, *limits):
        result = json.loads(subprocess.check_output(
            [etb, command, here / program, relation, *map(str, limits)], text=True))
        assert result["completion"] == "Complete", result
        return result

    ready = run("datalog", "release_gate.dl", "release_ready", 100000)
    missing = run("datalog", "release_gate.dl", "missing", 100000)
    metrics = run("datalog", "tool_metrics.dl", "metrics", 100000)
    slow = run("datalog", "tool_metrics.dl", "slow_tool", 100000)
    assert ready["answers"] == [["counter"]], ready
    assert missing["answers"] == [["controller", "consecution"]], missing
    assert metrics["answers"] == [["pvs", "2", "120", "30", "90", "60"],
                                 ["yices", "3", "60", "10", "40", "20"]], metrics
    assert slow["answers"] == [["pvs"]], slow
    probabilities = {}
    for relation, expected in {
        "plan_available": {("smt_proof",): 0.504, ("model_check",): 0.54},
        "service_available": {(): 0.7416},
        "service_unavailable": {(): 0.2584},
        "capacity": {("0",): 0.2584, ("1",): 0.4392, ("2",): 0.3024},
    }.items():
        report = run("probability", "availability.dl", relation, 100000, 16)
        answers = {tuple(row["row"]): row["probability"] for row in report["answers"]}
        assert answers.keys() == expected.keys(), report
        assert all(abs(answers[row] - probability) < 1e-12 for row, probability in expected.items()), report
        assert abs(report["probability_mass"] - 1) < 1e-12
        probabilities[relation] = report
    print(json.dumps({"release_ready": ready, "missing_proofs": missing,
                      "metrics": metrics, "slow_tool": slow, "probabilities": probabilities}, indent=2))


if __name__ == "__main__":
    main()
