use crate::{
    Result,
    datalog::{Completion, Database, Fact, Program, Provider, Row, Source},
    evidence::{digest, hex, id},
    model::{Expr, Model, Sort, Variable, timed},
    providers::yices::{Answer, Outcome, Yices},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Algorithm {
    Pdr,
    KInduction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Solver {
    Dpll,
    Mcsat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Refinement {
    None,
    Sample,
    Interpolate,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub steps: usize,
    pub frames: usize,
    pub refinements: usize,
    pub solver_seconds: u64,
    pub datalog_steps: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSettings {
    pub algorithm: Algorithm,
    pub solver: Solver,
    pub interpolation: bool,
    pub predecessor_projection: bool,
    pub refinement: Refinement,
    pub limits: Limits,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub yices_library: PathBuf,
    pub rules: PathBuf,
    pub settings: SearchSettings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchContract {
    pub settings: SearchSettings,
    pub rules: String,
    pub yices_sha256: String,
}

impl Profile {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path.parent().ok_or("search profile has no parent")?;
        let mut profile: Self = serde_json::from_slice(&fs::read(&path)?)?;
        profile.rules = base.join(&profile.rules).canonicalize()?;
        profile.yices_library = base.join(&profile.yices_library).canonicalize()?;
        Ok(profile)
    }

    pub fn contract(&self) -> Result<SearchContract> {
        let rules = fs::read_to_string(&self.rules)?;
        Program::parse(&rules)?;
        self.settings.validate()?;
        Ok(SearchContract {
            settings: self.settings.clone(),
            rules,
            yices_sha256: hex(&digest(&fs::read(&self.yices_library)?)),
        })
    }
}

impl SearchSettings {
    fn validate(&self) -> Result<()> {
        if (self.interpolation || self.refinement == Refinement::Interpolate)
            && self.solver != Solver::Mcsat
        {
            return Err("interpolation requires the MCSAT solver profile".into());
        }
        if self.limits.steps == 0
            || self.limits.frames == 0
            || self.limits.solver_seconds == 0
            || self.limits.datalog_steps == 0
        {
            return Err(
                "search steps, frames, solver time and Datalog steps must be positive".into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Conclusion {
    Candidate {
        invariant: Option<Expr>,
        k: Option<usize>,
        obligations: Vec<(String, Expr)>,
        depth: usize,
    },
    Counterexample {
        depth: usize,
        values: BTreeMap<String, String>,
        validation: String,
    },
    Unknown(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub model_id: String,
    pub contract_id: String,
    pub program_id: String,
    pub solver: String,
    pub mcsat: bool,
    pub steps: usize,
    pub conclusion: Conclusion,
    pub pvs_source: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub step: usize,
    pub snapshot_id: String,
    pub phase: String,
    pub decision: String,
    pub frames: Vec<Vec<Expr>>,
    pub obligations: Vec<(usize, Expr)>,
    pub derivations: Vec<(Fact, Source)>,
    pub queries: BTreeMap<String, Expr>,
    pub solver_answers: BTreeMap<String, Answer>,
}

type Cube = Vec<Expr>;
#[derive(Clone, Debug, Serialize)]
struct Obligation {
    level: usize,
    cube: Cube,
    suffix: Vec<Cube>,
}

#[derive(Clone, Debug, Serialize)]
struct State {
    phase: String,
    frames: Vec<BTreeSet<Expr>>,
    obligations: Vec<Obligation>,
    push: VecDeque<(usize, Expr)>,
    generalizing: Cube,
    lemma: Option<Expr>,
    deletion: usize,
    predicates: BTreeSet<Expr>,
    samples: BTreeSet<Expr>,
    refinements: usize,
    k: usize,
    base: usize,
}
impl State {
    fn new(algorithm: Algorithm, model: &Model) -> Self {
        let mut predicates: BTreeSet<_> = model.predicates.iter().cloned().collect();
        predicates.insert(model.property.clone());
        predicates.extend(
            model
                .file
                .state
                .iter()
                .filter(|v| v.sort == Sort::Bool)
                .map(|v| Expr::atom(&v.name)),
        );
        Self {
            phase: match algorithm {
                Algorithm::Pdr => "scan",
                Algorithm::KInduction => "base",
            }
            .into(),
            frames: vec![BTreeSet::from([model.initial.clone()]), BTreeSet::new()],
            obligations: Vec::new(),
            push: VecDeque::new(),
            generalizing: Vec::new(),
            lemma: None,
            deletion: 0,
            predicates,
            samples: BTreeSet::new(),
            refinements: 0,
            k: 1,
            base: 0,
        }
    }
    fn frame(&self, i: usize) -> Expr {
        Expr::all(self.frames[i].iter().cloned())
    }
    fn frontier(&self) -> usize {
        self.frames.len() - 1
    }
    fn current(&self) -> Result<&Obligation> {
        self.obligations
            .last()
            .ok_or_else(|| "empty obligation queue".into())
    }
    fn trial(&self) -> Cube {
        self.generalizing
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.deletion)
            .map(|(_, e)| e.clone())
            .collect()
    }
}

struct Query {
    expr: Expr,
    vars: Vec<Variable>,
    project: Vec<String>,
    predicates: Vec<Expr>,
    depth: usize,
    predecessor: bool,
}
struct Checked {
    answer: Answer,
    cube: Cube,
    depth: usize,
    predecessor: bool,
}
struct Primitives<'a> {
    model: &'a Model,
    state: &'a State,
    yices: &'a mut Yices,
    settings: &'a SearchSettings,
    cancelled: &'a AtomicBool,
    queries: BTreeMap<String, Query>,
    results: BTreeMap<String, Checked>,
    cubes: BTreeMap<String, Cube>,
}

impl Primitives<'_> {
    fn query(&self, purpose: &str) -> Result<Query> {
        let m = self.model;
        let s = self.state;
        let relative = |level: usize, cube: &[Expr]| {
            let cube = Expr::all(cube.iter().cloned());
            Expr::all([
                m.at(&s.frame(level - 1), 0),
                m.at(&cube, 0).negate(),
                m.at(&m.transition, 0),
                m.at(&cube, 1),
            ])
        };
        let (mut expr, depth, project_cube, project_trace) = match purpose {
            "bad" => (
                Expr::all([
                    m.at(&s.frame(s.frontier()), 0),
                    m.at(&m.property, 0).negate(),
                ]),
                0,
                true,
                false,
            ),
            "overlap" => (
                Expr::all([
                    m.at(&m.initial, 0),
                    m.at(&Expr::all(s.current()?.cube.clone()), 0),
                ]),
                0,
                false,
                false,
            ),
            "predecessor" => (
                relative(s.current()?.level, &s.current()?.cube),
                1,
                true,
                false,
            ),
            "trial_initial" => (
                Expr::all([m.at(&m.initial, 0), m.at(&Expr::all(s.trial()), 0)]),
                0,
                false,
                false,
            ),
            "trial_step" => (relative(s.current()?.level, &s.trial()), 1, false, false),
            "lemma_initial" => {
                let lemma = s.lemma.as_ref().ok_or("missing lemma")?;
                (
                    Expr::all([m.at(&m.initial, 0), m.at(lemma, 0).negate()]),
                    0,
                    false,
                    false,
                )
            }
            "lemma_step" => {
                let lemma = s.lemma.as_ref().ok_or("missing lemma")?;
                let level = s.current()?.level;
                (
                    Expr::all([
                        m.at(&s.frame(level - 1), 0),
                        m.at(lemma, 0),
                        m.at(&m.transition, 0),
                        m.at(lemma, 1).negate(),
                    ]),
                    1,
                    false,
                    false,
                )
            }
            "push" => {
                let (level, clause) = s.push.front().ok_or("empty push queue")?;
                (
                    Expr::all([
                        m.at(&s.frame(*level), 0),
                        m.at(&m.transition, 0),
                        m.at(clause, 1).negate(),
                    ]),
                    1,
                    false,
                    false,
                )
            }
            "trace" => {
                let o = s.current()?;
                let depth = o.suffix.len();
                let expr = Expr::all(
                    [m.at(&m.initial, 0), m.at(&m.property, depth).negate()]
                        .into_iter()
                        .chain(m.path(depth))
                        .chain(
                            std::iter::once(&o.cube)
                                .chain(&o.suffix)
                                .enumerate()
                                .map(|(i, c)| m.at(&Expr::all(c.clone()), i)),
                        ),
                );
                (expr, depth, false, true)
            }
            "base" => (base_formula(m, s.base), s.base, false, true),
            "step" => (step_formula(m, s.k), s.k, false, false),
            _ => return Err(format!("unknown query purpose {purpose}").into()),
        };
        let mut vars = m.declarations(depth);
        let mut project = Vec::new();
        let mut predicates = Vec::new();
        if project_cube {
            predicates = s.predicates.iter().cloned().collect();
            let mut conjuncts = vec![expr];
            for (i, p) in predicates.iter().enumerate() {
                let name = format!("etb_pred_{i}");
                conjuncts.push(Expr::call("=", [Expr::atom(&name), m.at(p, 0)]));
                vars.push(Variable {
                    name: name.clone(),
                    sort: Sort::Bool,
                });
                project.push(name);
            }
            expr = Expr::all(conjuncts);
            project.extend(m.file.state.iter().map(|v| timed(&v.name, 0)));
        } else if project_trace {
            project.extend(vars.iter().map(|v| v.name.clone()));
        }
        let predecessor = purpose == "predecessor";
        if predecessor && self.settings.predecessor_projection {
            project.extend(vars.iter().map(|v| v.name.clone()));
            project.sort();
            project.dedup();
        }
        Ok(Query {
            expr,
            vars,
            project,
            predicates,
            depth,
            predecessor,
        })
    }

    fn trace_partition(&self, cut: usize) -> Result<(Expr, Expr, usize)> {
        let m = self.model;
        let o = self.state.current()?;
        let depth = o.suffix.len();
        let cubes = std::iter::once(&o.cube)
            .chain(&o.suffix)
            .enumerate()
            .map(|(i, c)| m.at(&Expr::all(c.clone()), i))
            .collect::<Vec<_>>();
        let left = Expr::all(
            std::iter::once(m.at(&m.initial, 0))
                .chain((0..cut).map(|i| m.at(&m.transition, i)))
                .chain(cubes[..=cut].iter().cloned()),
        );
        let right = Expr::all(
            std::iter::once(m.at(&m.property, depth).negate())
                .chain((cut..depth).map(|i| m.at(&m.transition, i)))
                .chain(cubes[cut + 1..].iter().cloned()),
        );
        Ok((left, right, depth))
    }

    fn interpolant(&mut self, cut: usize) -> Result<Option<Expr>> {
        let (left, right, depth) = self.trace_partition(cut)?;
        let vars = self.model.declarations(depth);
        let timeout = Duration::from_secs(self.settings.limits.solver_seconds);
        let Some(e) = self
            .yices
            .interpolate(&vars, &left, &right, timeout, self.cancelled)?
        else {
            return Ok(None);
        };
        let at_cut: BTreeMap<_, _> = self
            .model
            .file
            .state
            .iter()
            .map(|v| (timed(&v.name, cut), Expr::atom(&v.name)))
            .collect();
        let mut names = BTreeSet::new();
        e.symbols(&mut names);
        if names.iter().any(|n| {
            !at_cut.contains_key(n) && !self.model.file.constants.iter().any(|v| v.name == *n)
        }) {
            return Ok(None);
        }
        if e == Expr::atom("true") || e == Expr::atom("false") {
            return Ok(None);
        }
        for formula in [
            Expr::all([left, e.clone().negate()]),
            Expr::all([right, e.clone()]),
        ] {
            if self
                .yices
                .check(&vars, &formula, &[], timeout, self.cancelled)?
                .outcome
                != Outcome::Unsat
            {
                return Ok(None);
            }
        }
        Ok(Some(e.substitute(&at_cut)))
    }

    fn blocking_interpolant(&mut self) -> Result<Option<Expr>> {
        if !self.settings.interpolation {
            return Ok(None);
        }
        let obligation = self.state.current()?;
        if obligation.level == 0 {
            return Ok(None);
        }
        let m = self.model;
        let cube = Expr::all(obligation.cube.clone());
        let a = Expr::all([
            m.at(&self.state.frame(obligation.level - 1), 0),
            m.at(&cube, 0).negate(),
            m.at(&m.transition, 0),
        ]);
        let b = m.at(&cube, 1);
        let vars = m.declarations(1);
        let timeout = Duration::from_secs(self.settings.limits.solver_seconds);
        let Some(lemma) = self
            .yices
            .interpolate(&vars, &a, &b, timeout, self.cancelled)?
        else {
            return Ok(None);
        };
        let mut symbols = BTreeSet::new();
        lemma.symbols(&mut symbols);
        let at_next: BTreeMap<_, _> = m
            .file
            .state
            .iter()
            .map(|v| (timed(&v.name, 1), Expr::atom(&v.name)))
            .collect();
        if symbols
            .iter()
            .any(|n| !at_next.contains_key(n) && !m.file.constants.iter().any(|v| v.name == *n))
        {
            return Ok(None);
        }
        // The interpolant must block the original cube. Datalog checks initiation
        // and relative induction before accepting it into a frame.
        if self
            .yices
            .check(
                &vars,
                &Expr::all([b, lemma.clone()]),
                &[],
                timeout,
                self.cancelled,
            )?
            .outcome
            != Outcome::Unsat
        {
            return Ok(None);
        }
        Ok(Some(lemma.substitute(&at_next)))
    }

    fn generalized_predecessor(&mut self, answer: &Answer) -> Result<Option<Expr>> {
        let model = self.model;
        let target = Expr::all(self.state.current()?.cube.clone());
        let query = Expr::all([model.at(&model.transition, 0), model.at(&target, 1)]);
        let vars = model.declarations(1);
        let next_and_input: Vec<_> = model
            .file
            .state
            .iter()
            .map(|v| timed(&v.name, 1))
            .chain(model.file.inputs.iter().map(|v| timed(&v.name, 0)))
            .collect();
        let mut needed = BTreeSet::new();
        query.symbols(&mut needed);
        let assignments = answer
            .values
            .iter()
            .filter(|(n, _)| needed.contains(*n))
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        let eliminate = next_and_input
            .into_iter()
            .filter(|n| needed.contains(n))
            .collect::<Vec<_>>();
        let projected = self
            .yices
            .generalize(&vars, &query, &assignments, &eliminate)?;
        let current: BTreeMap<_, _> = model
            .file
            .state
            .iter()
            .map(|v| (timed(&v.name, 0), Expr::atom(&v.name)))
            .collect();
        let mut names = BTreeSet::new();
        projected.symbols(&mut names);
        if names
            .iter()
            .any(|n| !current.contains_key(n) && !model.file.constants.iter().any(|v| v.name == *n))
        {
            return Ok(None);
        }
        Ok(Some(projected.substitute(&current)))
    }

    fn projection(&self, answer: &Answer) -> Cube {
        self.model
            .file
            .state
            .iter()
            .filter(|v| {
                matches!(
                    v.sort,
                    Sort::Bool | Sort::Int | Sort::Real | Sort::BitVector(_)
                )
            })
            .filter_map(|v| {
                let value = Expr::parse(answer.values.get(&timed(&v.name, 0))?).ok()?;
                Some(Expr::call("=", [Expr::atom(&v.name), value]))
            })
            .collect()
    }

    fn save_cube(&mut self, cube: Cube) -> Result<String> {
        let key = hex(&id(&cube)?);
        self.cubes.insert(key.clone(), cube);
        Ok(key)
    }
}

impl Provider for Primitives<'_> {
    fn inputs(&self, predicate: &str) -> Option<usize> {
        match predicate {
            "make_query" | "solve" | "cube" | "trace_interpolant" | "project_predecessor" => {
                Some(1)
            }
            "fixed_point" | "sample_refinement" | "blocking_interpolant" => Some(0),
            _ => None,
        }
    }
    fn invoke(&mut self, predicate: &str, input: &[String]) -> Result<Vec<Row>> {
        let row = match predicate {
            "make_query" => {
                let query = self.query(&input[0])?;
                let key = hex(&id(&(&input[0], &query.expr, &query.vars))?);
                self.queries.insert(key.clone(), query);
                vec![key]
            }
            "solve" => {
                let q = self.queries.get(&input[0]).ok_or("unknown query handle")?;
                let answer = match self.yices.check(
                    &q.vars,
                    &q.expr,
                    &q.project,
                    Duration::from_secs(self.settings.limits.solver_seconds),
                    self.cancelled,
                ) {
                    Ok(answer) => answer,
                    Err(e) => return Ok(vec![vec!["incomplete".into(), format!("Yices: {e}")]]),
                };
                let outcome = match answer.outcome {
                    Outcome::Sat => "sat",
                    Outcome::Unsat => "unsat",
                    Outcome::Unknown => {
                        return Ok(vec![vec!["incomplete".into(), "solver_unknown".into()]]);
                    }
                    Outcome::Interrupted => {
                        return Ok(vec![vec!["incomplete".into(), "interrupted".into()]]);
                    }
                };
                let mut cube = Vec::new();
                for (i, p) in q.predicates.iter().enumerate() {
                    match answer
                        .values
                        .get(&format!("etb_pred_{i}"))
                        .map(String::as_str)
                    {
                        Some("true") => cube.push(p.clone()),
                        Some("false") => cube.push(p.clone().negate()),
                        _ if answer.outcome == Outcome::Unsat => {}
                        _ => {
                            return Ok(vec![vec![
                                "incomplete".into(),
                                "unavailable predicate valuation".into(),
                            ]]);
                        }
                    }
                }
                let key = hex(&id(&(&input[0], &answer))?);
                self.results.insert(
                    key.clone(),
                    Checked {
                        answer,
                        cube,
                        depth: q.depth,
                        predecessor: q.predecessor,
                    },
                );
                vec![outcome.into(), key]
            }
            "project_predecessor" => {
                let checked = self.results.get(&input[0]).ok_or("unknown answer handle")?;
                if self.settings.predecessor_projection
                    && checked.predecessor
                    && checked.answer.outcome == Outcome::Sat
                {
                    match self.generalized_predecessor(&checked.answer.clone()) {
                        Ok(Some(e)) => vec!["found".into(), self.save_cube(vec![e])?],
                        Ok(None) => vec!["absent".into(), "none".into()],
                        Err(e) => return Err(e),
                    }
                } else {
                    vec!["absent".into(), "none".into()]
                }
            }
            "cube" => {
                let c = self
                    .results
                    .get(&input[0])
                    .ok_or("unknown answer handle")?
                    .cube
                    .clone();
                vec![self.save_cube(c)?]
            }
            "fixed_point" => {
                let f = (1..self.state.frontier())
                    .find(|i| self.state.frames[*i] == self.state.frames[*i + 1]);
                match f {
                    Some(i) => vec!["found".into(), i.to_string()],
                    None => vec!["absent".into(), "none".into()],
                }
            }
            "blocking_interpolant" => match self.blocking_interpolant() {
                Ok(Some(lemma)) => vec!["found".into(), self.save_cube(vec![lemma])?],
                Ok(None) => vec!["absent".into(), "none".into()],
                Err(e) => return Err(e),
            },
            "trace_interpolant" => {
                if self.settings.refinement != Refinement::Interpolate
                    || self.state.refinements >= self.settings.limits.refinements
                {
                    vec!["absent".into(), "none".into()]
                } else {
                    match self.interpolant(input[0].parse()?) {
                        Ok(Some(e)) if !self.state.predicates.contains(&e) => {
                            vec!["found".into(), self.save_cube(vec![e])?]
                        }
                        Ok(_) => vec!["absent".into(), "none".into()],
                        Err(e) => return Err(e),
                    }
                }
            }
            "sample_refinement" => {
                let fresh: Vec<_> = self
                    .state
                    .samples
                    .difference(&self.state.predicates)
                    .cloned()
                    .collect();
                if self.settings.refinement != Refinement::Sample
                    || self.state.refinements >= self.settings.limits.refinements
                    || fresh.is_empty()
                {
                    vec!["absent".into(), "none".into()]
                } else {
                    vec!["found".into(), self.save_cube(fresh)?]
                }
            }
            _ => return Err("unknown workflow predicate".into()),
        };
        Ok(vec![row])
    }
}

fn base_formula(m: &Model, depth: usize) -> Expr {
    Expr::all(
        [m.at(&m.initial, 0), m.at(&m.property, depth).negate()]
            .into_iter()
            .chain(m.path(depth)),
    )
}
fn step_formula(m: &Model, k: usize) -> Expr {
    Expr::all(
        m.path(k)
            .into_iter()
            .chain((0..k).map(|i| m.at(&m.property, i)))
            .chain([m.at(&m.property, k).negate()]),
    )
}

pub fn invariant_obligations(model: &Model, invariant: &Expr) -> Result<Vec<(String, Expr)>> {
    model.check_state_formula(invariant)?;
    Ok(vec![
        (
            "initiation".into(),
            Expr::all([model.at(&model.initial, 0), model.at(invariant, 0).negate()]),
        ),
        (
            "consecution".into(),
            Expr::all([
                model.at(invariant, 0),
                model.at(&model.transition, 0),
                model.at(invariant, 1).negate(),
            ]),
        ),
        (
            "safety".into(),
            Expr::all([
                model.at(invariant, 0),
                model.at(&model.property, 0).negate(),
            ]),
        ),
    ])
}
pub fn induction_obligations(model: &Model, k: usize) -> Result<Vec<(String, Expr)>> {
    if !(1..=64).contains(&k) {
        return Err("certificate k must be between 1 and 64".into());
    }
    let mut obligations: Vec<_> = (0..k)
        .map(|j| (format!("base_{j}"), base_formula(model, j)))
        .collect();
    obligations.push(("induction_step".into(), step_formula(model, k)));
    Ok(obligations)
}

pub fn reconstruct(
    model: &Model,
    conclusion: &Conclusion,
) -> Result<Option<(String, Vec<String>)>> {
    let (clauses, depth) = match conclusion {
        Conclusion::Candidate {
            invariant: Some(j),
            k: None,
            ..
        } => (invariant_obligations(model, j)?, 1),
        Conclusion::Candidate {
            invariant: None,
            k: Some(k),
            ..
        } => (induction_obligations(model, *k)?, *k),
        _ => return Ok(None),
    };
    Ok(Some((
        model.certificate(&clauses, depth)?,
        clauses.into_iter().map(|(name, _)| name).collect(),
    )))
}

pub fn run(
    model: &Model,
    library: &Path,
    contract: &SearchContract,
    cancelled: &AtomicBool,
    mut event: impl FnMut(Event),
) -> Result<Report> {
    contract.settings.validate()?;
    if hex(&digest(&fs::read(library)?)) != contract.yices_sha256 {
        return Err("Yices library changed after the search contract was loaded".into());
    }
    let settings = &contract.settings;
    let limits = &settings.limits;
    let algorithm = settings.algorithm;
    let program = Program::parse(&contract.rules)?;
    let mut yices = Yices::open(library, settings.solver, settings.interpolation)?;
    let model_id = hex(&id(&model.file)?);
    let program_id = hex(&id(&contract.rules)?);
    let mut state = State::new(algorithm, model);
    let mut steps = 0;
    let mut conclusion = Conclusion::Unknown("workflow budget exhausted".into());
    for i in 0..limits.steps {
        if cancelled.load(Ordering::Relaxed) {
            conclusion = Conclusion::Unknown("cancelled".into());
            break;
        }
        steps = i + 1;
        let mut db = Database::default();
        let flag = |x| if x { "yes" } else { "no" };
        for (rel, value) in [
            ("phase", state.phase.as_str()),
            (
                "refinement_mode",
                match settings.refinement {
                    Refinement::None => "none",
                    Refinement::Sample => "sample",
                    Refinement::Interpolate => "interpolate",
                },
            ),
            (
                "queue",
                if state.obligations.is_empty() {
                    "empty"
                } else {
                    "pending"
                },
            ),
            (
                "positive_level",
                flag(state.obligations.last().is_some_and(|o| o.level > 0)),
            ),
            (
                "deletion",
                if state.deletion < state.generalizing.len() {
                    "ready"
                } else {
                    "done"
                },
            ),
            (
                "push_task",
                if state.push.is_empty() {
                    "done"
                } else {
                    "ready"
                },
            ),
            ("base_remaining", flag(state.base + 1 < state.k)),
            ("can_increase", flag(state.k < limits.frames)),
        ] {
            db.input(rel, vec![value.into()]);
        }
        if state.phase == "refine" {
            db.input(
                "trace_cut",
                vec![(state.current()?.suffix.len() / 2).to_string()],
            );
        }
        let mut primitives = Primitives {
            model,
            state: &state,
            yices: &mut yices,
            settings,
            cancelled,
            queries: BTreeMap::new(),
            results: BTreeMap::new(),
            cubes: BTreeMap::new(),
        };
        if program.run(&mut db, &mut primitives, limits.datalog_steps)? != Completion::Complete {
            conclusion = Conclusion::Unknown("Datalog derivation budget exhausted".into());
            break;
        }
        let mut decisions = db.rows("next");
        let Some(decision) = decisions.next() else {
            conclusion =
                Conclusion::Unknown(format!("no applicable Datalog rule in {}", state.phase));
            break;
        };
        if decisions.next().is_some() {
            return Err("ambiguous workflow: multiple next decisions".into());
        }
        let [phase, op, arg, _] = decision.as_slice() else {
            return Err("next requires four arguments".into());
        };
        let mut next = state.clone();
        next.phase = phase.clone();
        event(Event {
            step: i,
            snapshot_id: hex(&id(&state)?),
            phase: state.phase.clone(),
            decision: format!("{op} → {phase}"),
            frames: state
                .frames
                .iter()
                .map(|f| f.iter().cloned().collect())
                .collect(),
            obligations: state
                .obligations
                .iter()
                .map(|o| (o.level, Expr::all(o.cube.clone())))
                .collect(),
            queries: primitives
                .queries
                .iter()
                .map(|(id, q)| (id.clone(), q.expr.clone()))
                .collect(),
            solver_answers: primitives
                .results
                .iter()
                .map(|(id, result)| (id.clone(), result.answer.clone()))
                .collect(),
            derivations: db
                .relations
                .iter()
                .flat_map(|(name, rows)| {
                    rows.iter().map(move |(r, s)| {
                        (
                            Fact {
                                predicate: name.clone(),
                                row: r.clone(),
                            },
                            s.clone(),
                        )
                    })
                })
                .collect(),
        });
        for result in primitives.results.values() {
            if settings.refinement == Refinement::Sample && result.answer.outcome == Outcome::Sat {
                next.samples.extend(primitives.projection(&result.answer));
            }
        }
        let cube = || {
            primitives
                .cubes
                .get(arg)
                .cloned()
                .ok_or("unknown cube handle")
        };
        match op.as_str() {
            "keep" => {}
            "enqueue_bad" => next.obligations.push(Obligation {
                level: state.frontier(),
                cube: cube()?,
                suffix: Vec::new(),
            }),
            "enqueue_predecessor" => {
                let o = state.current()?;
                if o.level == 0 {
                    return Err("predecessor below frame zero".into());
                }
                let mut suffix = vec![o.cube.clone()];
                suffix.extend(o.suffix.clone());
                next.obligations.push(Obligation {
                    level: o.level - 1,
                    cube: cube()?,
                    suffix,
                });
            }
            "check_lemma" => {
                let items = cube()?;
                let [lemma] = items.as_slice() else {
                    return Err("expected one interpolant".into());
                };
                next.lemma = Some(lemma.clone());
            }
            "learn_lemma" => {
                let level = state.current()?.level;
                let lemma = state.lemma.as_ref().ok_or("missing accepted lemma")?;
                for i in 1..=level {
                    next.frames[i].insert(lemma.clone());
                }
                next.obligations.pop();
                next.lemma = None;
            }
            "start_generalize" => {
                next.lemma = None;
                next.generalizing = state.current()?.cube.clone();
                next.deletion = 0;
            }
            "reject_deletion" => next.deletion += 1,
            "accept_deletion" => next.generalizing = state.trial(),
            "learn" => {
                let level = state.current()?.level;
                let clause = Expr::all(state.generalizing.clone()).negate();
                for i in 1..=level {
                    next.frames[i].insert(clause.clone());
                }
                next.obligations.pop();
            }
            "start_push" => {
                next.push.clear();
                for i in 1..state.frontier() {
                    next.push.extend(
                        state.frames[i]
                            .difference(&state.frames[i + 1])
                            .cloned()
                            .map(|c| (i, c)),
                    );
                }
            }
            "push_clause" | "skip_push" => {
                let (i, c) = next.push.pop_front().ok_or("empty propagation queue")?;
                if op == "push_clause" {
                    next.frames[i + 1].insert(c);
                }
            }
            "extend" => {
                if state.frontier() >= limits.frames {
                    conclusion = Conclusion::Unknown("frame bound".into());
                    break;
                }
                next.frames.push(BTreeSet::new());
            }
            "refine" => {
                next.predicates.extend(cube()?);
                next.refinements += 1;
                next.frames.truncate(2);
                next.frames[1].clear();
                next.obligations.clear();
                next.push.clear();
            }
            "advance_base" => next.base += 1,
            "increase_k" => {
                next.k += 1;
                next.base = 0;
            }
            "unknown" => {
                conclusion = Conclusion::Unknown(arg.clone());
                break;
            }
            "invariant" => {
                let frame: usize = arg.parse()?;
                if frame == 0 || frame > state.frontier() {
                    return Err("invalid invariant frame".into());
                }
                let inv = state.frame(frame);
                let clauses = invariant_obligations(model, &inv)?;
                conclusion = Conclusion::Candidate {
                    invariant: Some(inv),
                    k: None,
                    obligations: clauses,
                    depth: 1,
                };
                break;
            }
            "induction" => {
                let clauses = induction_obligations(model, state.k)?;
                conclusion = Conclusion::Candidate {
                    invariant: None,
                    k: Some(state.k),
                    obligations: clauses,
                    depth: state.k,
                };
                break;
            }
            "trace" => {
                let result = primitives.results.get(arg).ok_or("unknown trace result")?;
                let d = result.depth;
                let values = result.answer.values.clone();
                conclusion = match crate::model::validate_trace(model, d, &values) {
                    Ok(()) => Conclusion::Counterexample {
                        depth: d,
                        values,
                        validation: "source expression evaluation".into(),
                    },
                    Err(e) => Conclusion::Unknown(format!("unvalidated solver trace: {e}")),
                };
                break;
            }
            _ => return Err(format!("unknown workflow operation {op}").into()),
        }
        state = next;
    }
    let pvs_source = match &conclusion {
        Conclusion::Candidate {
            obligations, depth, ..
        } => model.certificate(obligations, *depth).ok(),
        _ => None,
    };
    Ok(Report {
        model_id,
        program_id,
        contract_id: hex(&id(contract)?),
        solver: format!("Yices {} ({})", yices.version, yices.path),
        mcsat: yices.mcsat,
        steps,
        conclusion,
        pvs_source,
    })
}
