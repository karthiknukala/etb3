use ed25519_dalek::SigningKey;
use evidential_toolbus::{
    cyberlogic::{self, Bundle, Formula as F, Query, Rule, Term},
    datalog::{Completion, Database, Program},
    evidence::{Operation, Signed, Store, digest},
};
use std::collections::BTreeSet;
fn a(s: &str) -> F {
    F::Atom(s.into(), vec![])
}
fn imp(a: F, b: F) -> F {
    F::Implies(Box::new(a), Box::new(b))
}

#[test]
fn constructive_quantified_hypothesis_is_scoped() {
    let px = F::Atom("p".into(), vec![Term::Bound(0)]);
    let query = Query {
        goal: F::Forall(Box::new(imp(px.clone(), px))),
        policy: vec![],
        attestations: vec![],
    };
    let proof = cyberlogic::search(&query, 100, 10).unwrap().unwrap();
    proof.bundle.check(proof.root, &query.goal, &[]).unwrap();
    let unprovable = Query {
        goal: a("p"),
        ..query
    };
    assert!(cyberlogic::search(&unprovable, 100, 10).unwrap().is_none());
}

#[test]
fn signatures_require_explicit_authority_and_cannot_leak_across_knowledge() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let principal = key.verifying_key().to_bytes();
    let attestation = Signed::new(a("result"), &key, "claim").unwrap();
    let says = F::Attests(principal, Box::new(a("result")));
    let query = Query {
        goal: a("result"),
        policy: vec![],
        attestations: vec![attestation.clone()],
    };
    assert!(cyberlogic::search(&query, 100, 10).unwrap().is_none());
    let query = Query {
        policy: vec![imp(says.clone(), a("result"))],
        ..query
    };
    let proof = cyberlogic::search(&query, 100, 10).unwrap().unwrap();
    assert!(proof.bundle.check(proof.root, &query.goal, &[]).is_err());
    let mut b = Bundle::default();
    let leaf = b.add(says.clone(), Rule::External(attestation)).unwrap();
    let modal = F::Knows(BTreeSet::from([[8; 32]]), Box::new(says));
    let root = b.add(modal.clone(), Rule::Knowledge(leaf)).unwrap();
    assert!(b.check(root, &modal, &[]).is_err());
}

#[test]
fn knowledge_restriction_and_tamper_detection() {
    let k = [1; 32];
    let j = [2; 32];
    let policy = vec![
        F::Knows(BTreeSet::from([k]), Box::new(a("p"))),
        F::Knows(BTreeSet::from([j]), Box::new(imp(a("p"), a("q")))),
    ];
    let query = Query {
        goal: F::Knows(BTreeSet::from([k, j]), Box::new(a("q"))),
        policy,
        attestations: vec![],
    };
    let mut proof = cyberlogic::search(&query, 1000, 15).unwrap().unwrap();
    proof.bundle.nodes.get_mut(&proof.root).unwrap().rule = Rule::Assume;
    assert!(
        proof
            .bundle
            .check(proof.root, &query.goal, &query.policy)
            .is_err()
    );
}

#[test]
fn recursive_datalog_reaches_fixed_point() {
    let source = "edge(a,b). edge(b,c). edge(c,a).
        path(?x,?y) :- edge(?x,?y).
        path(?x,?y) :- path(?x,?z), edge(?z,?y).";
    let program = Program::parse(source).unwrap();
    let mut db = Database::default();
    assert_eq!(
        program.run(&mut db, &mut (), 1000).unwrap(),
        Completion::Complete
    );
    assert_eq!(db.rows("path").count(), 9);
}

#[test]
fn operation_identity_survives_retries() {
    let mut store = Store::open(":memory:").unwrap();
    let request = digest(b"command");
    assert_eq!(store.begin("job", request).unwrap(), Operation::Started);
    assert_eq!(store.begin("job", request).unwrap(), Operation::Uncertain);
    assert!(store.begin("job", digest(b"other")).is_err());
    store.finish("job", request, b"receipt").unwrap();
    assert_eq!(
        store.begin("job", request).unwrap(),
        Operation::Complete(b"receipt".to_vec())
    );
    assert!(store.finish("job", request, b"different").is_err());
}

#[test]
fn external_evidence_cannot_bind_a_universal_variable() {
    let key = SigningKey::from_bytes(&[9; 32]);
    let principal = key.verifying_key().to_bytes();
    let open = F::Atom("p".into(), vec![Term::Eigen(0)]);
    let evidence = Signed::new(open.clone(), &key, "claim").unwrap();
    let mut bundle = Bundle::default();
    let leaf = bundle
        .add(
            F::Attests(principal, Box::new(open)),
            Rule::External(evidence),
        )
        .unwrap();
    let goal = F::Forall(Box::new(F::Attests(
        principal,
        Box::new(F::Atom("p".into(), vec![Term::Bound(0)])),
    )));
    let root = bundle.add(goal.clone(), Rule::Forall(0, leaf)).unwrap();
    assert!(bundle.check(root, &goal, &[]).is_err());
}

#[test]
fn grounded_rule_instances_share_one_substitution() {
    use evidential_toolbus::datalog::Fact;
    let program = Program::parse("path(?x,?z) :- edge(?x,?y), path(?y,?z).").unwrap();
    let fact = |predicate: &str, args: &[&str]| Fact {
        predicate: predicate.into(),
        row: args.iter().map(|s| (*s).into()).collect(),
    };
    let head = fact("path", &["a", "c"]);
    let first = fact("edge", &["a", "b"]);
    assert!(
        program
            .check_instance(0, &head, &[first.clone(), fact("path", &["b", "c"])])
            .is_ok()
    );
    assert!(
        program
            .check_instance(0, &head, &[first, fact("path", &["d", "c"])])
            .is_err()
    );
}
