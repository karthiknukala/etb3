use evidential_toolbus::datalog::{Completion, Database, Program, Provider, Row, Source};

fn evaluate(source: &str) -> Database {
    let mut db = Database::default();
    assert_eq!(
        Program::parse(source)
            .unwrap()
            .run(&mut db, &mut (), 100_000)
            .unwrap(),
        Completion::Complete
    );
    db
}
fn rows(db: &Database, predicate: &str) -> Vec<Vec<String>> {
    db.rows(predicate).cloned().collect()
}

#[test]
fn negation_waits_for_recursive_lower_strata_and_recomputes_after_inputs_change() {
    let program = Program::parse("safe(?x) :- node(?x), not reachable(?x). reachable(?y) :- reachable(?x), edge(?x,?y). reachable(a). edge(a,b). node(b). node(c).").unwrap();
    let mut db = Database::default();
    assert_eq!(
        program.run(&mut db, &mut (), 10_000).unwrap(),
        Completion::Complete
    );
    assert_eq!(rows(&db, "safe"), vec![vec!["c"]]);
    db.input("reachable", vec!["c".into()]);
    assert_eq!(
        program.run(&mut db, &mut (), 10_000).unwrap(),
        Completion::Complete
    );
    assert!(rows(&db, "safe").is_empty());
    assert_eq!(
        program.run(&mut db, &mut (), 1).unwrap(),
        Completion::Budget
    );
    assert!(
        db.relations
            .values()
            .flat_map(|r| r.values())
            .all(|s| matches!(s, Source::Input))
    );
}

#[test]
fn rejects_negative_cycles_aggregate_cycles_and_unsafe_variables() {
    for source in [
        "p(?x) :- seed(?x), not q(?x). q(?x) :- p(?x).",
        "p(count<?x>) :- p(?x).",
    ] {
        assert!(Program::parse(source).is_err());
    }
    for source in [
        "p(?x) :- not q(?x).",
        "p(?x) :- lt(?x,3).",
        "p(sum<?x>) :- q(?y).",
        "p(?x) :- q(sum<?x>).",
    ] {
        assert!(
            Program::parse(source)
                .unwrap()
                .run(&mut Database::default(), &mut (), 1000)
                .is_err()
        );
    }
}

#[test]
fn aggregation_uses_distinct_substitutions_with_grouping_and_empty_identities() {
    let db = evaluate(
        "a(t,r1,10). a(t,r2,10). a(t,r3,40). a(t,r3,40). total(?t,count<?r>,sum<?v>,min<?v>,max<?v>,avg<?v>) :- a(?t,?r,?v). empty(count<>,sum<?v>) :- absent(?v). undefined(min<?v>) :- absent(?v).",
    );
    assert_eq!(
        rows(&db, "total"),
        vec![vec!["t", "3", "60", "10", "40", "20"]]
    );
    assert_eq!(rows(&db, "empty"), vec![vec!["0", "0"]]);
    assert!(rows(&db, "undefined").is_empty());
    assert!(matches!(
        db.relations["total"].values().next().unwrap(),
        Source::EvaluatedRule { .. }
    ));
    let db =
        evaluate("same(?x) :- a(?x). same(?x) :- b(?x). a(x). b(x). total(count<?x>) :- same(?x).");
    assert_eq!(rows(&db, "total"), vec![vec!["1"]]);
}

struct Failing;
impl Provider for Failing {
    fn inputs(&self, name: &str) -> Option<usize> {
        (name == "remote").then_some(1)
    }
    fn invoke(&mut self, _: &str, _: &[String]) -> evidential_toolbus::Result<Vec<Row>> {
        Err("incomplete remote result".into())
    }
}
#[test]
fn incomplete_provider_never_establishes_absence() {
    let p = Program::parse("accept(?x) :- item(?x), not remote(?x). item(a).").unwrap();
    let mut db = Database::default();
    assert!(p.run(&mut db, &mut Failing, 1000).is_err());
    assert!(rows(&db, "accept").is_empty());
}

#[test]
fn possible_worlds_handle_shared_events_negation_and_aggregate_distributions() {
    let p = Program::parse(include_str!("../examples/datalog/availability.dl")).unwrap();
    let result = p.probabilities("service_available", 100_000, 16).unwrap();
    assert_eq!(result.worlds, 16);
    assert!((result.answers[0].probability - 0.7416).abs() < 1e-12);
    let complement = p.probabilities("service_unavailable", 100_000, 16).unwrap();
    assert!((complement.answers[0].probability - 0.2584).abs() < 1e-12);
    let capacities = p.probabilities("capacity", 100_000, 16).unwrap();
    let expected = [("0", 0.2584), ("1", 0.4392), ("2", 0.3024)];
    for ((value, probability), actual) in expected.into_iter().zip(capacities.answers) {
        assert_eq!(actual.row, [value]);
        assert!((actual.probability - probability).abs() < 1e-12);
    }
    assert!(p.probabilities("service_available", 100_000, 15).is_err());
    assert!(p.probabilities("service_available", 1, 16).is_err());
    assert!(p.run(&mut Database::default(), &mut (), 100_000).is_err());
}

#[test]
fn completion_guard_and_numeric_comparison_evidence_are_checked() {
    struct Partial;
    impl Provider for Partial {
        fn inputs(&self, _: &str) -> Option<usize> {
            None
        }
        fn invoke(&mut self, _: &str, _: &[String]) -> evidential_toolbus::Result<Vec<Row>> {
            unreachable!()
        }
        fn complete(&self) -> bool {
            false
        }
    }
    let program = Program::parse("accept() :- not reject().").unwrap();
    assert!(
        program
            .run(&mut Database::default(), &mut Partial, 1000)
            .is_err()
    );
    let db = evaluate("value(1.25). small(?x) :- value(?x), lt(?x,2).");
    assert_eq!(rows(&db, "small"), vec![vec!["1.25"]]);
    let good = evidential_toolbus::datalog::Fact {
        predicate: "lt".into(),
        row: vec!["1.25".into(), "2".into()],
    };
    Program::check_comparison(&good).unwrap();
    let bad = evidential_toolbus::datalog::Fact {
        row: vec!["3".into(), "2".into()],
        ..good
    };
    assert!(Program::check_comparison(&bad).is_err());
    let bad = Program::parse("small() :- lt(NaN,2).").unwrap();
    assert!(bad.run(&mut Database::default(), &mut (), 1000).is_err());
}

#[test]
fn probabilities_reject_invalid_inputs_and_validate_recursive_derivations() {
    for source in [
        "1.1::p(a).",
        "-0.1::p(a).",
        "0.5::p(?x).",
        "0.5::p(a) :- q(a).",
    ] {
        assert!(Program::parse(source).is_err());
    }
    assert!(
        Program::parse("0.5::p(a). 0.3::p(a).")
            .unwrap()
            .probabilities("p", 1000, 4)
            .is_err()
    );
    assert!(
        Program::parse("0.5::p(a). q() :- p(a,b).")
            .unwrap()
            .probabilities("q", 1000, 4)
            .is_err()
    );
    let p=Program::parse("0.5::edge(a,b). 0.4::edge(b,a). path(?x,?y) :- edge(?x,?y). path(?x,?z) :- path(?x,?y), edge(?y,?z).").unwrap();
    let result = p.probabilities("path", 10000, 4).unwrap();
    let cycle = result.answers.iter().find(|a| a.row == ["a", "a"]).unwrap();
    assert!((cycle.probability - 0.2).abs() < 1e-12);
}
