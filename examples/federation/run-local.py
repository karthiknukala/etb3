"""Start loopback ETB nodes from a network manifest and independently check a run."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def exercise(args, network_path, directory):
    network = json.loads(network_path.read_text())
    limits = network["limits"]
    timeout = limits["query_seconds"] + limits["connect_seconds"]
    workflow = network["workflow"]
    stages = workflow["stages"]
    roles = ["coordinator", "solver", "checker"]
    if not args.tables_only:
        roles.append("sal")
    ports = {role: args.port + index for index, role in enumerate(roles)}
    etb, openssl = args.etb.resolve(strict=True), args.openssl.resolve(strict=True)
    directories = {role: directory / f"{role}.json" for role in roles}
    host, days = network["host"], str(network["certificate_days"])
    key_size = f"rsa:{network['rsa_bits']}"

    def crypto(*arguments):
        subprocess.run([openssl, *arguments], cwd=directory, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    crypto("req", "-x509", "-newkey", key_size, "-nodes", "-days", days,
           "-subj", "/CN=ETB demonstration CA", "-keyout", "ca.key", "-out", "ca.pem")
    (directory / "extensions").write_text(
        f"subjectAltName=DNS:{host}\nextendedKeyUsage=serverAuth,clientAuth\n")
    principals = {}
    for role in roles:
        crypto("req", "-newkey", key_size, "-nodes", "-subj", f"/CN={host}",
               "-keyout", f"{role}.key", "-out", f"{role}.csr")
        crypto("x509", "-req", "-days", days, "-in", f"{role}.csr", "-CA", "ca.pem",
               "-CAkey", "ca.key", "-CAcreateserial", "-extfile", "extensions", "-out", f"{role}.pem")
        seed = directory / f"{role}.seed"
        with os.fdopen(os.open(seed, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as f:
            f.write(os.urandom(32))
        principals[role] = subprocess.check_output([etb, "principal", seed], text=True).strip()

    def peer(role):
        return {"endpoint": f"https://{host}:{ports[role]}",
                "principal": list(bytes.fromhex(principals[role])), "server_ca": "ca.pem"}

    def permission(role, relation):
        return {"Atom": ["may_query", [{"Symbol": principals[role]}, {"Symbol": relation}]]}

    profiles = {name: str(Path(path).resolve(strict=True)) for name, path in args.search_profile}
    trust = {}
    for role in roles:
        config = {"listen": f"{network['bind']}:{ports[role]}",
                  "tls_cert": f"{role}.pem", "tls_key": f"{role}.key", "client_ca": "ca.pem",
                  "signing_key": f"{role}.seed", "database": f"{role}.sqlite",
                  "program": f"{role}.dl", "limits": limits,
                  "peers": {name: peer(name) for name in roles if name != role},
                  "exports": [], "policy": [], "tabled_exports": [], "routes": {},
                  "request_inputs": {}, "providers": {}, "artifact_readers": []}
        if args.tables_only:
            if role == "checker":
                continue  # The table demo uses this identity only as a client.
            other = "solver" if role == "coordinator" else "coordinator"
            table = network["tables"]
            source = table[f"{role}_program"]
            config["routes"] = {name: {**route, "peer": other} for name, route in table["routes"].items()}
            relations = sorted({route["predicate"] for route in table["routes"].values()})
            config["exports"] = config["tabled_exports"] = relations
            config["policy"] = [permission(caller, relation) for caller in [other, "checker"] for relation in relations]
        elif role == "coordinator":
            source = workflow["program"]
            relation = workflow["entry"]
            config["exports"] = [relation]
            config["request_inputs"] = {relation: 4}
            config["policy"] = [permission("checker", relation)]
            config["routes"] = {
                stage["route"]: {"peer": name, "predicate": stage["export"], "inputs": stage["inputs"]}
                for name, stage in stages.items()
            }
        else:
            stage = stages[role]
            source, relation = stage["program"], stage["export"]
            config["exports"] = [relation]
            config["request_inputs"] = {relation: stage["inputs"]}
            config["policy"] = [permission("coordinator", relation)]
            providers = {
                "sal": {"kind": "sal", "configuration": str(args.sal.resolve())},
                "solver": {"kind": "yices", "profiles": profiles,
                           "max_evidence_bytes": workflow["max_search_evidence_bytes"]},
                "checker": {"kind": "pvs", "configuration": str(args.pvs.resolve()), "workspace": "proofs"},
            }
            config["providers"] = {stage["provider"]: providers[role]}
        program = directory / config["program"]
        shutil.copyfile(network_path.parent / source, program)
        trust[role] = {"principal": peer(role)["principal"], "program": program.read_text(), "policy": config["policy"]}
        write_json(directories[role], config)

    if args.tables_only:
        client = json.loads(directories["coordinator"].read_text())
        client.update(tls_cert="checker.pem", tls_key="checker.key", signing_key="checker.seed",
                      peers={"coordinator": peer("coordinator")}, routes={}, providers={},
                      policy=[], exports=[], request_inputs={}, tabled_exports=[])
        table = network["tables"]
        shutil.copyfile(network_path.parent / table["consumer_program"], directory / "consumer.dl")
        client.update(listen=f"{network['bind']}:{ports['checker']}", program="consumer.dl",
                      peers={"coordinator": peer("coordinator"), "self": peer("checker")},
                      routes={"remote_completed_paths": {"peer": "coordinator", "predicate": "path", "inputs": 1}},
                      providers={"estimate": {"kind": "probability",
                                              "program": str((network_path.parent / table["probability_program"]).resolve()),
                                              **table["probability_limits"]}},
                      exports=["reachability_summary", "unreachable", "availability", "low_availability"],
                      request_inputs={name: 1 for name in ["reachability_summary", "unreachable", "availability", "low_availability"]},
                      policy=[permission("checker", name) for name in ["reachability_summary", "unreachable", "availability", "low_availability"]])
        write_json(directories["checker"], client)

    def stage_binding(role):
        return {key: stages[role][key] for key in ("route", "export", "provider")}

    def query_events(command):
        stream = subprocess.check_output(command, text=True, timeout=timeout)
        return [json.loads(line)["value"]["reply"] for line in stream.splitlines()]

    processes = {}

    def stop(process):
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=network["shutdown_seconds"])
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    def reject(command):
        result = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
        if result.returncode == 0:
            raise RuntimeError("a modified or unauthorized request was accepted")
        return result.stderr

    try:
        for role in roles:
            with (directory / f"{role}.log").open("w") as out:
                processes[role] = subprocess.Popen([etb, "serve", directories[role]], stdout=out, stderr=out)
        until = time.monotonic() + network["startup_seconds"]
        while not all("listening" in (directory / f"{role}.log").read_text() for role in processes):
            if any(p.poll() is not None for p in processes.values()) or time.monotonic() > until:
                raise RuntimeError("nodes did not start")
            time.sleep(0.05)

        if args.tables_only:
            def query(relation, *prefix):
                return query_events([etb, "query", directories["checker"], "coordinator", relation, *prefix])

            events = query("path", "a")
            rows = sorted(e["Answer"]["row"] for e in events if "Answer" in e)
            assert rows == [["a", "b"], ["a", "c"], ["a", "d"], ["a", "e"]], events
            first = next(e["Answer"] for e in events if e.get("Answer", {}).get("row") == ["a", "b"])
            assert first["derivation"][0][1]["Rule"]["index"] == 1, first
            summary = next(e["TableSummary"] for e in events if "TableSummary" in e)
            assert summary["tables"] >= 3 and events[-1] == {"Done": "Complete"}, events
            empty = query("empty")
            assert not any("Answer" in e for e in empty) and empty[-1] == {"Done": "Complete"}, empty
            def consumer(relation, argument):
                return query_events([etb, "query", directories["checker"], "self", relation, argument])
            count = consumer("reachability_summary", "a")
            (count_row,) = [event["Answer"]["row"] for event in count if "Answer" in event]
            assert count_row == ["a", "4"], count
            absent = consumer("unreachable", "a")
            (absent_row,) = [event["Answer"]["row"] for event in absent if "Answer" in event]
            assert absent_row == ["a", "z"], absent
            availability = consumer("availability", "service_available")
            (probability_row,) = [event["Answer"]["row"] for event in availability if "Answer" in event]
            assert abs(float(probability_row[1])-0.7416) < 1e-12
            (evidence,) = [event["Tool"]["evidence"] for event in availability if "Probability" in event.get("Tool", {}).get("evidence", {})]
            evidence_file = directory / "probability-evidence.json"
            write_json(evidence_file, evidence)
            replay = [etb, "check-probability", evidence_file, principals["checker"],
                      str(network["tables"]["probability_limits"]["max_steps"]),
                      str(network["tables"]["probability_limits"]["max_worlds"])]
            assert subprocess.check_output(replay, text=True).strip() == "verified"
            reject([*replay[:3], principals["solver"], *replay[4:]])
            evidence["Probability"]["report"]["answers"][0]["probability"] = 1.0
            write_json(evidence_file, evidence)
            reject(replay)
            decision = consumer("low_availability", "service_available")
            assert any(event.get("Answer", {}).get("row") == ["service_available"] for event in decision)
            stop(processes["solver"])
            unavailable = query("path", "a")
            assert "Incomplete" in unavailable[-1]
            no_false_absence = consumer("unreachable", "a")
            assert "Incomplete" in no_false_absence[-1] and not any("Answer" in event for event in no_false_absence)
            return {"rows": rows, **summary, "empty_cycle_completed": True,
                    "unavailable_peer_incomplete": True, "completed_table_aggregate": count_row,
                    "completed_table_negation": absent_row, "shared_event_availability": float(probability_row[1]),
                    "probability_policy": "low_availability", "incomplete_peer_never_proves_absence": True,
                    "signed_probability_replayed": True, "probability_tamper_rejected": True}


        model = args.model.resolve(strict=True)
        entry = workflow["entry"]
        trust.update(entry=entry, export_stage=stage_binding("sal"), search_stage=stage_binding("solver"),
                     sal_execution_id=subprocess.check_output([etb, "identify-sal", args.sal.resolve()], text=True).strip(),
                     pvs_execution_id=subprocess.check_output([etb, "identify-pvs", args.pvs.resolve()], text=True).strip(),
                     replay_stage=stage_binding("checker"), searches={
                         name: json.loads(subprocess.check_output([etb, "describe-search", config], text=True))
                         for name, config in profiles.items()
                     })
        trust_path, certificate = directory / "trust.json", directory / "workflow.cbor"
        write_json(trust_path, trust)
        request = [etb, "federated-sal-verify", directories["checker"], "coordinator",
                   entry, model, args.theorem, args.profile]
        certify = [*request, "--certificate", certificate, trust_path]
        if args.expect_counterexample:
            replies = query_events(request)
            assert replies[-1] == {"Done": "Complete"}, replies[-1]
            (row,) = (e["Answer"]["row"] for e in replies if "Answer" in e)
            (sal_report,) = (
                event["value"]["reply"]["Tool"]["evidence"]["Sal"]["report"]
                for reply in replies if "Upstream" in reply for event in reply["Upstream"]["events"]
                if "Sal" in event["value"]["reply"].get("Tool", {}).get("evidence", {})
            )
            transcript = sal_report["model_check"]["stdout"]
            counterexample, pvs = json.loads(row[5])["Counterexample"], json.loads(row[6])
            assert sal_report["sxml"] == row[4] and "Counterexample:" in transcript
            assert pvs["status"] == "not_applicable"
            assert "SAL reported a counterexample" in reject(certify) and not certificate.exists()
            return {"unsafe_certificate_rejected": True, "sal_model_check": transcript,
                    "yices_counterexample": counterexample, "pvs": pvs}

        sxml = directory / "model.sxml"
        issued = json.loads(subprocess.check_output([*certify, "--sxml", sxml], text=True, timeout=timeout))
        assert "permission" in reject([*request[:2], directories["solver"], *request[3:]]).lower()
        for child in processes.values():
            stop(child)
        offline = [etb, "check-sal-workflow", certificate, trust_path, model, args.theorem, args.profile]
        verified = json.loads(subprocess.check_output(offline, text=True, timeout=timeout))
        assert issued == verified and hashlib.sha256(sxml.read_bytes()).hexdigest() == verified["sal"]["sxml_hash"]
        wrong_model = directory / model.name
        wrong_model.write_bytes(model.read_bytes() + b"\n")
        reject([*offline[:4], wrong_model, *offline[5:]])
        changed_trust = directory / "changed-trust.json"
        modified = json.loads(trust_path.read_text())
        modified["checker"]["policy"] = []
        write_json(changed_trust, modified)
        reject([*offline[:3], changed_trust, *offline[4:]])
        modified = json.loads(trust_path.read_text())
        modified["searches"][args.profile]["settings"]["limits"]["frames"] += 1
        write_json(changed_trust, modified)
        reject([*offline[:3], changed_trust, *offline[4:]])
        modified = json.loads(trust_path.read_text())
        modified["searches"][args.profile]["rules"] += "\n% different pinned rules\n"
        write_json(changed_trust, modified)
        reject([*offline[:3], changed_trust, *offline[4:]])
        corrupt = directory / "corrupt.cbor"
        contents = bytearray(certificate.read_bytes())
        contents[-3] ^= 1
        corrupt.write_bytes(contents)
        reject([*offline[:2], corrupt, *offline[3:]])
        if args.artifacts:
            args.artifacts.mkdir(parents=True, exist_ok=False)
            for file in [certificate, trust_path, sxml]:
                shutil.copyfile(file, args.artifacts / file.name)
        return {"verified": True, "offline": True, "profile": args.profile, "sal": verified["sal"],
                "obligations": verified["obligations"], "receipt": verified["receipt"],
                "unauthorized_query_rejected": True, "modified_source_rejected": True,
                "modified_policy_rejected": True, "modified_search_configuration_rejected": True,
                "modified_search_rules_rejected": True, "tamper_rejected": True}
    except Exception:
        for role in processes:
            print(f"{role}: {(directory / f'{role}.log').read_text()[-4000:]}", file=sys.stderr)
        raise
    finally:
        for child in processes.values():
            stop(child)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--etb", type=Path, required=True)
    parser.add_argument("--openssl", type=Path, required=True)
    parser.add_argument("--network", type=Path, required=True)
    parser.add_argument("--port", type=int, required=True, help="first loopback port")
    parser.add_argument("--tables-only", action="store_true")
    parser.add_argument("--sal", type=Path)
    parser.add_argument("--pvs", type=Path)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--theorem")
    parser.add_argument("--search-profile", action="append", nargs=2, metavar=("NAME", "FILE"))
    parser.add_argument("--profile")
    parser.add_argument("--expect-counterexample", action="store_true")
    parser.add_argument("--artifacts", type=Path, help="new directory for certificate, SXML and public trust")
    args = parser.parse_args()
    if not args.tables_only:
        if not all([args.sal, args.pvs, args.model, args.theorem, args.search_profile, args.profile]):
            parser.error("the SAL workflow requires --sal, --pvs, --model, --theorem, --search-profile and --profile")
        names = [name for name, _ in args.search_profile]
        if args.profile not in names or len(names) != len(set(names)):
            parser.error("specify unique search profile names and select one of them")
    if args.artifacts and (args.tables_only or args.expect_counterexample):
        parser.error("--artifacts requires a safety certificate run")
    args.search_profile = args.search_profile or []
    with tempfile.TemporaryDirectory(prefix="etb-federation-") as temp:
        print(json.dumps(exercise(args, args.network.resolve(strict=True), Path(temp)), indent=2))


if __name__ == "__main__":
    main()
