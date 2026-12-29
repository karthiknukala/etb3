use evidential_toolbus::{
    evidence::{digest, hex},
    sal,
    workflow::{
        self, Algorithm, Conclusion, Limits, Refinement, SearchContract, SearchSettings, Solver,
    },
};
use std::{fs, path::PathBuf, sync::atomic::AtomicBool};

#[test]
fn yices_workflows_preserve_late_counterexamples() {
    let Some(path) = std::env::var_os("YICES_LIBRARY").map(PathBuf::from) else {
        eprintln!("YICES_LIBRARY is required for native solver tests");
        return;
    };
    let model = |source: &str| sal::import(source).unwrap().model;
    let yices_sha256 = hex(&digest(&fs::read(&path).unwrap()));
    let unsafe_model = model(include_str!("../examples/sal/sal_late_violation.sxml"));
    let counter = model(include_str!("../examples/sal/sal_signal.sxml"));
    for (algorithm, rules) in [
        (Algorithm::Pdr, include_str!("../programs/pdr.dl")),
        (
            Algorithm::KInduction,
            include_str!("../programs/k_induction.dl"),
        ),
    ] {
        let run = |m| {
            let contract = SearchContract {
                rules: rules.into(),
                yices_sha256: yices_sha256.clone(),
                settings: SearchSettings {
                    algorithm,
                    solver: Solver::Dpll,
                    interpolation: false,
                    predecessor_projection: false,
                    refinement: if algorithm == Algorithm::Pdr {
                        Refinement::Sample
                    } else {
                        Refinement::None
                    },
                    limits: Limits {
                        steps: 400,
                        frames: 12,
                        refinements: 4,
                        solver_seconds: 3,
                        datalog_steps: 2000,
                    },
                },
            };
            workflow::run(m, &path, &contract, &AtomicBool::new(false), |_| {}).unwrap()
        };
        assert!(matches!(
            run(&unsafe_model).conclusion,
            Conclusion::Counterexample { depth: 2, .. }
        ));
        assert!(matches!(
            run(&counter).conclusion,
            Conclusion::Candidate { .. }
        ));
    }
}

#[test]
fn certification_reconstructs_obligations_from_model() {
    let model = sal::import(include_str!("../examples/sal/sal_late_violation.sxml"))
        .unwrap()
        .model;
    let forged = Conclusion::Candidate {
        invariant: None,
        k: Some(2),
        obligations: vec![],
        depth: 0,
    };
    let (source, names) = workflow::reconstruct(&model, &forged).unwrap().unwrap();
    assert_eq!(names, ["base_0", "base_1", "induction_step"]);
    assert!(source.contains("etb_t2_sal_count"));
}
