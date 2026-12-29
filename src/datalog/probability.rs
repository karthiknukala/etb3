//! Finite independent Bernoulli facts with exact possible-world enumeration.
use super::*;

#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub probability: f64,
    pub fact: Fact,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marginal {
    pub row: Row,
    pub probability: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub program_id: String,
    pub completion: Completion,
    pub worlds: usize,
    pub steps_remaining: usize,
    pub max_steps: usize,
    pub max_worlds: usize,
    pub probability_mass: f64,
    pub answers: Vec<Marginal>,
}

impl Program {
    /// Enumerate every supported world and run the full stratified program in it.
    /// The budget is shared across worlds. Exhaustion returns no partial marginals.
    pub fn probabilities(
        &self,
        relation: &str,
        max_steps: usize,
        max_worlds: usize,
    ) -> Result<Report> {
        let uncertain = self
            .choices
            .iter()
            .filter(|c| c.probability > 0.0 && c.probability < 1.0)
            .count();
        let worlds = 1usize
            .checked_shl(uncertain.try_into()?)
            .ok_or("probability world count exceeds machine range")?;
        if worlds > max_worlds {
            return Err(
                format!("probability query needs {worlds} worlds, limit is {max_worlds}").into(),
            );
        }
        let mut deterministic = self.clone();
        deterministic.choices.clear();
        deterministic.validate(&())?;
        let mut arities = BTreeMap::new();
        for clause in &self.clauses {
            for atom in std::iter::once(&clause.head).chain(&clause.body) {
                arities.insert(atom.relation(), atom.args.len());
            }
        }
        let mut names = BTreeSet::new();
        for choice in &self.choices {
            if !choice.probability.is_finite() || !(0.0..=1.0).contains(&choice.probability) {
                return Err("probability must be finite and between zero and one".into());
            }
            if arities
                .insert(&choice.fact.predicate, choice.fact.row.len())
                .is_some_and(|arity| arity != choice.fact.row.len())
            {
                return Err("probabilistic fact has inconsistent predicate arity".into());
            }
            if !names.insert(choice.fact.clone()) {
                return Err("duplicate probabilistic fact; name a shared event once".into());
            }
            if choice.fact.predicate.starts_with("recorded_") || builtin(&choice.fact.predicate) {
                return Err("probabilistic fact uses a reserved predicate".into());
            }
        }
        let mut budget = max_steps;
        let mut sums = BTreeMap::<Row, f64>::new();
        let mut mass = 0.0;
        for world in 0..worlds {
            budget = budget
                .checked_sub(1)
                .ok_or("probability inference exhausted its shared step budget")?;
            let mut db = Database::default();
            let mut weight = 1.0;
            let mut bit = 0;
            for choice in &self.choices {
                let present = match choice.probability {
                    0.0 => false,
                    1.0 => true,
                    _ => {
                        let present = world & (1 << bit) != 0;
                        bit += 1;
                        weight *= if present {
                            choice.probability
                        } else {
                            1.0 - choice.probability
                        };
                        present
                    }
                };
                if present {
                    db.input(&choice.fact.predicate, choice.fact.row.clone());
                }
            }
            if weight == 0.0 {
                return Err("probability weight underflow; reduce the event set".into());
            }
            // Run with the same evaluator and shared operation budget.
            let mut evaluator = Evaluator {
                db: &mut db,
                provider: &mut (),
                calls: BTreeMap::new(),
                budget,
            };
            if evaluator.program(&deterministic)? != Completion::Complete {
                return Err("probability inference exhausted its shared step budget".into());
            }
            budget = evaluator.budget;
            mass += weight;
            for row in db.rows(relation) {
                *sums.entry(row.clone()).or_default() += weight;
            }
        }
        let program_id = hex(&id(&(&self.clauses, &self.choices))?);
        Ok(Report {
            program_id,
            completion: Completion::Complete,
            worlds,
            steps_remaining: budget,
            max_steps,
            max_worlds,
            probability_mass: mass,
            answers: sums
                .into_iter()
                .map(|(row, probability)| Marginal { row, probability })
                .collect(),
        })
    }
}
