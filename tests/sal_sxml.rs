use evidential_toolbus::{
    model::{Model, validate_trace},
    sal,
};
use std::collections::BTreeMap;

const SIGNAL: &str = include_str!("../examples/sal/sal_signal.sxml");
const LATE_VIOLATION: &str = include_str!("../examples/sal/sal_late_violation.sxml");

#[test]
fn sal_transition_preserves_unassigned_state() {
    let imported = sal::import(SIGNAL).unwrap();
    assert_eq!(imported.context, "sal_signal");
    assert_eq!(imported.module, "counter");
    assert_eq!(imported.property, "no_early_signal");

    // A false goal lets the trace validator check arbitrary reachable prefixes.
    let mut file = imported.model.file;
    file.property = "false".into();
    let model = Model::new(file).unwrap();
    let mut values = BTreeMap::from([
        ("etb_t0_sal_count".into(), "0".into()),
        ("etb_t0_sal_signal".into(), "false".into()),
        ("etb_t1_sal_count".into(), "1".into()),
        ("etb_t1_sal_signal".into(), "false".into()),
    ]);
    validate_trace(&model, 1, &values).unwrap();
    values.insert("etb_t1_sal_signal".into(), "true".into());
    assert!(validate_trace(&model, 1, &values).is_err());
}

#[test]
fn sal_else_and_safety_goal_validate_the_native_counterexample() {
    let model = sal::import(LATE_VIOLATION).unwrap().model;
    let values = ["0", "1", "2", "2"]
        .into_iter()
        .enumerate()
        .map(|(time, count)| (format!("etb_t{time}_sal_count"), count.into()))
        .collect();
    assert!(validate_trace(&model, 1, &values).is_err());
    validate_trace(&model, 2, &values).unwrap();
    validate_trace(&model, 3, &values).unwrap();

    let liveness = LATE_VIOLATION.replace("(NAMEEXPR G)", "(NAMEEXPR F)");
    assert_ne!(liveness, LATE_VIOLATION);
    assert!(sal::import(&liveness).is_err());
}
