//! Offline verification of certificates for the SAL, Yices and PVS Datalog workflow.
use super::*;
use crate::{
    cyberlogic::{Bundle, Rule},
    evidence::digest,
    providers::pvs::Replay,
    workflow::{self, Conclusion, Report},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ToolEvidence {
    Probability {
        claim: Signed<Formula>,
        relation: String,
        program: String,
        report: Box<crate::datalog::probability::Report>,
    },
    Sal {
        claim: Signed<Formula>,
        report: Box<crate::sal::Export>,
    },
    Search {
        claim: Signed<Formula>,
        report: Box<Report>,
        trace: Vec<workflow::Event>,
    },
    Replay {
        claim: Signed<Formula>,
        source: String,
        proof: Vec<u8>,
    },
}

fn atom(name: &str, args: impl IntoIterator<Item = String>) -> Formula {
    Formula::Atom(name.into(), args.into_iter().map(Term::Symbol).collect())
}
fn hash(value: &str) -> String {
    hex(&digest(value.as_bytes()))
}

fn search_atom(
    algorithm: &str,
    model: &str,
    candidate: &str,
    report: &Report,
    trace: Digest,
) -> Result<Formula> {
    Ok(atom(
        "yices_search",
        [
            algorithm.into(),
            hash(model),
            hash(candidate),
            hex(&id(report)?),
            hex(&trace),
        ],
    ))
}
fn replay_atom(model: &str, candidate: &str, receipt: &str, source: &str, proof: &[u8]) -> Formula {
    atom(
        "pvs_replay",
        [
            hash(model),
            hash(candidate),
            receipt.into(),
            hash(source),
            hex(&digest(proof)),
        ],
    )
}
fn sal_atom(
    context: &str,
    theorem: &str,
    source: &str,
    report: &crate::sal::Export,
) -> Result<Formula> {
    Ok(atom(
        "sal_export",
        [
            context.into(),
            theorem.into(),
            hash(source),
            hash(&report.sxml),
            hex(&id(report)?),
        ],
    ))
}

impl ToolEvidence {
    /// Verify the expected signer and independently replay a probability report.
    pub fn check_probability(
        &self,
        expected: Principal,
        max_steps: usize,
        max_worlds: usize,
    ) -> Result<()> {
        let Self::Probability {
            claim,
            relation,
            program,
            report,
        } = self
        else {
            return Err("expected probability inference evidence".into());
        };
        claim.verify("claim")?;
        if claim.author != expected {
            return Err("probability attestation has an unexpected signer".into());
        }
        let expected_claim = atom(
            "probability_inference",
            [relation.clone(), hash(program), hex(&id(report.as_ref())?)],
        );
        if claim.value != expected_claim {
            return Err("probability attestation does not bind this program and report".into());
        }
        if report.max_steps > max_steps || report.max_worlds > max_worlds {
            return Err("probability replay exceeds the verifier's configured limits".into());
        }
        let replay = Program::parse(program)?.probabilities(
            relation,
            report.max_steps,
            report.max_worlds,
        )?;
        if encode(&replay)? != encode(report.as_ref())? {
            return Err("probability report differs from independent replay".into());
        }
        Ok(())
    }

    pub(super) fn probability(
        key: &SigningKey,
        relation: &str,
        program: &str,
        report: crate::datalog::probability::Report,
    ) -> Result<Self> {
        let statement = atom(
            "probability_inference",
            [relation.into(), hash(program), hex(&id(&report)?)],
        );
        Ok(Self::Probability {
            claim: Signed::new(statement, key, "claim")?,
            relation: relation.into(),
            program: program.into(),
            report: Box::new(report),
        })
    }
    pub(super) fn sal_export(
        key: &SigningKey,
        context: &str,
        theorem: &str,
        source: &str,
        report: crate::sal::Export,
    ) -> Result<Self> {
        let claim = Signed::new(sal_atom(context, theorem, source, &report)?, key, "claim")?;
        Ok(Self::Sal {
            claim,
            report: Box::new(report),
        })
    }
    pub(super) fn search(
        key: &SigningKey,
        algorithm: &str,
        model: &str,
        candidate: &str,
        report: Report,
        trace: Vec<workflow::Event>,
    ) -> Result<Self> {
        let claim = Signed::new(
            search_atom(algorithm, model, candidate, &report, id(&trace)?)?,
            key,
            "claim",
        )?;
        Ok(Self::Search {
            claim,
            report: Box::new(report),
            trace,
        })
    }
    pub(super) fn replay(
        key: &SigningKey,
        model: &str,
        candidate: &str,
        receipt: &str,
        source: &str,
        proof: &[u8],
    ) -> Result<Self> {
        let claim = Signed::new(
            replay_atom(model, candidate, receipt, source, proof),
            key,
            "claim",
        )?;
        Ok(Self::Replay {
            claim,
            source: source.into(),
            proof: proof.to_vec(),
        })
    }
}

/// A verification authority with its exact Datalog program text and Cyberlogic policy.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Authority {
    pub principal: Principal,
    pub program: String,
    pub policy: Vec<Formula>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub route: String,
    pub export: String,
    pub provider: String,
}

/// Verifier-supplied pins for authorities, stage bindings and tool configurations.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    pub coordinator: Authority,
    pub solver: Authority,
    pub checker: Authority,
    pub sal: Authority,
    pub entry: String,
    pub export_stage: Stage,
    pub search_stage: Stage,
    pub replay_stage: Stage,
    pub searches: BTreeMap<String, workflow::SearchContract>,
    pub sal_execution_id: String,
    pub pvs_execution_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Certificate {
    pub version: u32,
    pub events: Vec<Signed<Event>>,
    pub proof: Proof,
}

#[derive(Clone, Debug, Serialize)]
pub struct Verified {
    pub goal: Formula,
    pub model: String,
    pub candidate: String,
    pub receipt: String,
    pub proof_hash: String,
    pub obligations: Vec<String>,
    pub sal: VerifiedSal,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerifiedSal {
    pub context: String,
    pub module: String,
    pub theorem: String,
    pub source_hash: String,
    pub sxml_hash: String,
    pub model_check: String,
    #[serde(skip)]
    pub sxml: String,
}

/// Source bytes and property pinned independently by the verifier.
#[derive(Clone, Copy)]
pub struct Input<'a> {
    pub context: &'a str,
    pub theorem: &'a str,
    pub source: &'a str,
}
impl Input<'_> {
    pub fn prefix(self, profile: &str) -> Row {
        vec![
            profile.into(),
            self.context.into(),
            self.theorem.into(),
            self.source.into(),
        ]
    }
}

struct Transcript<'a> {
    request: Signed<Ask>,
    row: &'a Row,
    derivation: &'a [(Fact, Source)],
    upstream: &'a [Signed<Event>],
    tool: Option<&'a ToolEvidence>,
}

fn transcript<'a>(
    events: &'a [Signed<Event>],
    authority: &Authority,
    predicate: &str,
    prefix: &[String],
) -> Result<Transcript<'a>> {
    let mut ctx = None;
    let mut answer = None;
    let mut upstream = None;
    let mut tool = None;
    let program_id = id(&authority.program)?;
    let policy_id = id(&authority.policy)?;
    let mut request_id = None;
    for (index, event) in events.iter().enumerate() {
        event.verify("query-event")?;
        let e = &event.value;
        if event.author != authority.principal
            || e.sequence != index as u64
            || e.program != program_id
            || e.policy != policy_id
        {
            return Err(
                "query transcript signer, sequence, program or policy does not match trust".into(),
            );
        }
        if request_id
            .replace(e.request)
            .is_some_and(|r| r != e.request)
        {
            return Err("mixed requests in transcript".into());
        }
        match &e.reply {
            Reply::Context {
                ask,
                authorization: proof,
            } if index == 0 => {
                let ask: Signed<Ask> = decode(ask)?;
                ask.verify("query")?;
                if id(&ask)? != e.request
                    || ask.value.audience != authority.principal
                    || ask.value.predicate != predicate
                    || ask.value.prefix != prefix
                {
                    return Err("signed query does not match expected workflow call".into());
                }
                let proof: Proof = decode(proof)?;
                proof.bundle.check(
                    proof.root,
                    &authorization(ask.author, predicate),
                    &authority.policy,
                )?;
                ctx = Some(ask);
            }
            Reply::Answer { row, derivation } if answer.is_none() => {
                answer = Some((row, derivation))
            }
            Reply::Upstream { events } if upstream.is_none() => upstream = Some(events.as_slice()),
            Reply::Tool { evidence } if tool.is_none() => tool = Some(evidence.as_ref()),
            Reply::Done(Completion::Complete) if index + 1 == events.len() => {}
            Reply::Incomplete(reason) => {
                return Err(format!("workflow query incomplete: {reason}").into());
            }
            Reply::Done(Completion::Budget) => {
                return Err("workflow query exceeded its inference budget".into());
            }
            _ => return Err("unexpected or incomplete workflow transcript".into()),
        }
    }
    if !matches!(
        events.last().map(|e| &e.value.reply),
        Some(Reply::Done(Completion::Complete))
    ) {
        return Err("workflow query has no successful completion".into());
    }
    let (row, derivation) = answer.ok_or("missing workflow answer")?;
    if !row.starts_with(prefix) {
        return Err("workflow row does not match request".into());
    }
    Ok(Transcript {
        request: ctx.ok_or("missing query context")?,
        row,
        derivation,
        upstream: upstream.unwrap_or_default(),
        tool,
    })
}

/// The solver is the authority for native observations. Check the Horn
/// applications that turn those observations into each Datalog decision.
fn validate_search_trace(
    trace: &[workflow::Event],
    rules: &str,
    report: &Report,
    settings: &workflow::SearchSettings,
) -> Result<()> {
    if trace.is_empty() || trace.len() != report.steps || trace.len() > settings.limits.steps {
        return Err("Yices workflow trace is missing steps".into());
    }
    let program = Program::parse(rules)?;
    for (index, event) in trace.iter().enumerate() {
        if event.step != index || event.derivations.len() > settings.limits.datalog_steps {
            return Err("invalid Yices workflow trace index or fact count".into());
        }
        let facts: BTreeMap<_, _> = event
            .derivations
            .iter()
            .map(|(f, s)| (f.clone(), s))
            .collect();
        if facts.len() != event.derivations.len() {
            return Err("duplicate search trace facts".into());
        }
        let mut decisions = facts.keys().filter(|f| f.predicate == "next");
        let decision = decisions.next().ok_or("missing search decision")?;
        let [phase, op, ..] = decision.row.as_slice() else {
            return Err("invalid search decision arity".into());
        };
        if decisions.next().is_some()
            || event.decision != format!("{op} → {phase}")
            || trace.get(index + 1).is_some_and(|e| &e.phase != phase)
            || (index + 1 == trace.len()
                && (phase != "done"
                    || op
                        != if settings.algorithm == workflow::Algorithm::Pdr {
                            "invariant"
                        } else {
                            "induction"
                        }))
        {
            return Err("Yices workflow decision does not match trace".into());
        }
        fn visit(
            f: &Fact,
            facts: &BTreeMap<Fact, &Source>,
            program: &Program,
            visited: &mut BTreeSet<Fact>,
            active: &mut BTreeSet<Fact>,
        ) -> Result<()> {
            if visited.contains(f) {
                return Ok(());
            }
            if !active.insert(f.clone()) || active.len() > 128 {
                return Err("cyclic or deep search derivation".into());
            }
            match facts.get(f).ok_or("missing search decision premise")? {
                Source::Input => {
                    if ![
                        "phase",
                        "queue",
                        "positive_level",
                        "deletion",
                        "push_task",
                        "base_remaining",
                        "can_increase",
                        "trace_cut",
                    ]
                    .contains(&f.predicate.as_str())
                    {
                        return Err("search trace contains unexpected input premise".into());
                    }
                }
                Source::Provider { inputs } => {
                    if !f.row.starts_with(inputs) {
                        return Err("search primitive input mismatch".into());
                    }
                }
                Source::Comparison => Program::check_comparison(f)?,
                Source::EvaluatedRule { .. } => {
                    return Err(
                        "closed-relation observations require their signed evaluation snapshots"
                            .into(),
                    );
                }
                Source::Rule { index, premises } => {
                    program.check_instance(*index, f, premises)?;
                    for premise in premises {
                        visit(premise, facts, program, visited, active)?;
                    }
                }
            }
            active.remove(f);
            visited.insert(f.clone());
            Ok(())
        }
        let mut used = BTreeSet::new();
        visit(decision, &facts, &program, &mut used, &mut BTreeSet::new())?;
        if !used.contains(&fact("phase", vec![event.phase.clone()])) {
            return Err("search decision is missing its phase premise".into());
        }
        for f in used.iter().filter(|f| f.predicate == "solve") {
            let [query, status, answer] = f.row.as_slice() else {
                return Err("invalid solver evidence arity".into());
            };
            let result = event
                .solver_answers
                .get(answer)
                .ok_or("missing signed native solver result")?;
            let expected = match result.outcome {
                crate::providers::yices::Outcome::Sat => "sat",
                crate::providers::yices::Outcome::Unsat => "unsat",
                _ => return Err("incomplete Yices result used as a search premise".into()),
            };
            if status != expected
                || !event.queries.contains_key(query)
                || answer != &hex(&id(&(query, result))?)
            {
                return Err("native solver evidence does not match the search premise".into());
            }
        }
    }
    Ok(())
}

fn validate_replay(
    report: &Replay,
    source: &str,
    proof: &[u8],
    obligations: &[String],
) -> Result<()> {
    if !report.verified
        || report.source_hash != hash(source)
        || report.obligations != obligations
        || report.proof_hash.as_deref() != Some(&hex(&digest(proof)))
        || proof.is_empty()
    {
        return Err("PVS report does not establish the reconstructed obligations".into());
    }
    let mut replayed = BTreeSet::new();
    for (operation, value) in &report.transcript {
        if operation != "verify" {
            continue;
        }
        if value["isolated"] != true || value["native"]["verified"] != true {
            return Err("PVS verification record did not freshly replay".into());
        }
        let details = value["native"]["details"]
            .as_array()
            .ok_or("missing native replay details")?;
        if details.is_empty() {
            return Err("empty native replay details".into());
        }
        for detail in details {
            if detail["proved"] != true || detail["chain"] != "complete" {
                return Err("PVS replay chain is incomplete".into());
            }
            if let Some((_, name)) = detail["formula"]
                .as_str()
                .and_then(|f| f.rsplit_once("#etb_certificate#"))
            {
                replayed.insert(name);
            }
        }
    }
    if !obligations
        .iter()
        .chain(&report.tccs)
        .all(|n| replayed.contains(n.as_str()))
    {
        return Err("PVS replay omitted an obligation or TCC".into());
    }
    Ok(())
}

struct Lowering {
    bundle: Bundle,
    policy: Vec<Formula>,
}

fn fact_atom(authority: Principal, request: Digest, fact: &Fact) -> Result<Formula> {
    Ok(atom(
        "datalog_fact",
        [
            hex(&authority),
            hex(&request),
            fact.predicate.clone(),
            hex(&id(&fact.row)?),
        ],
    ))
}
fn implication(premises: impl DoubleEndedIterator<Item = Formula>, head: Formula) -> Formula {
    premises.rfold(head, |b, a| Formula::Implies(Box::new(a), Box::new(b)))
}

impl Lowering {
    fn assume(&mut self, f: Formula) -> Result<Digest> {
        self.policy.push(f.clone());
        self.bundle.add(f, Rule::Assume)
    }
    fn derive(&mut self, goal: Formula, premises: &[(Formula, Digest)]) -> Result<Digest> {
        let mut formula = implication(premises.iter().map(|(f, _)| f.clone()), goal);
        let mut p = self.assume(formula.clone())?;
        for (_, arg) in premises {
            let Formula::Implies(_, next) = formula else {
                return Err("invalid grounded implication".into());
            };
            formula = *next;
            p = self.bundle.add(formula.clone(), Rule::Apply(p, *arg))?;
        }
        Ok(p)
    }
    fn external(&mut self, claim: &Signed<Formula>) -> Result<(Formula, Digest)> {
        claim.verify("claim")?;
        let goal = Formula::Attests(claim.author, Box::new(claim.value.clone()));
        let id = self
            .bundle
            .add(goal.clone(), Rule::External(claim.clone()))?;
        Ok((goal, id))
    }

    fn query(
        &mut self,
        t: &Transcript,
        authority: &Authority,
        providers: &BTreeMap<Fact, (Formula, Digest)>,
    ) -> Result<(Formula, Digest)> {
        let predicate = &t.request.value.predicate;
        let request = id(&t.request)?;
        let program = Program::parse(&authority.program)?;
        let facts: BTreeMap<_, _> = t.derivation.iter().map(|(f, s)| (f.clone(), s)).collect();
        if facts.len() != t.derivation.len() || facts.len() > 128 {
            return Err("duplicate facts or too many facts in workflow derivation".into());
        }
        let root = Fact {
            predicate: predicate.clone(),
            row: t.row.clone(),
        };
        let input = Fact {
            predicate: "request".into(),
            row: t.request.value.prefix.clone(),
        };
        let mut state = LowerQuery {
            authority: authority.principal,
            request,
            program,
            facts,
            input,
            providers,
            active: BTreeSet::new(),
            checked: BTreeMap::new(),
        };
        let result = state.visit(self, &root)?;
        if state.checked.len() != state.facts.len()
            || !providers.keys().all(|f| state.checked.contains_key(f))
        {
            return Err(
                "workflow answer omits required tool or includes unused derivations".into(),
            );
        }
        Ok(result)
    }
}

struct LowerQuery<'a> {
    authority: Principal,
    request: Digest,
    program: Program,
    facts: BTreeMap<Fact, &'a Source>,
    input: Fact,
    providers: &'a BTreeMap<Fact, (Formula, Digest)>,
    active: BTreeSet<Fact>,
    checked: BTreeMap<Fact, (Formula, Digest)>,
}
impl LowerQuery<'_> {
    fn visit(&mut self, l: &mut Lowering, f: &Fact) -> Result<(Formula, Digest)> {
        if let Some(result) = self.checked.get(f) {
            return Ok(result.clone());
        }
        if !self.active.insert(f.clone()) {
            return Err("cyclic workflow evidence".into());
        }
        let formula = fact_atom(self.authority, self.request, f)?;
        let proof = match self.facts.get(f).ok_or("missing workflow premise")? {
            Source::Input if *f == self.input => l.assume(formula.clone())?,
            Source::Rule { index, premises } => {
                self.program.check_instance(*index, f, premises)?;
                let arguments = premises
                    .iter()
                    .map(|p| self.visit(l, p))
                    .collect::<Result<Vec<_>>>()?;
                l.derive(formula.clone(), &arguments)?
            }
            Source::Comparison => {
                Program::check_comparison(f)?;
                l.assume(formula.clone())?
            }
            Source::Provider { inputs } if f.row.starts_with(inputs) => {
                let supported = self
                    .providers
                    .get(f)
                    .ok_or("unsubstantiated workflow provider fact")?;
                l.derive(formula.clone(), std::slice::from_ref(supported))?
            }
            _ => return Err("workflow premise has no authorized source".into()),
        };
        let result = (formula, proof);
        self.active.remove(f);
        self.checked.insert(f.clone(), result.clone());
        Ok(result)
    }
}

fn fact(name: &str, row: Row) -> Fact {
    Fact {
        predicate: name.into(),
        row,
    }
}

fn reconstruct(
    events: &[Signed<Event>],
    trust: &Trust,
    input: Input<'_>,
    profile: &str,
) -> Result<(Lowering, Digest, Verified)> {
    let principals = BTreeSet::from([
        trust.coordinator.principal,
        trust.solver.principal,
        trust.checker.principal,
        trust.sal.principal,
    ]);
    if principals.len() != 4 {
        return Err("workflow requires four separate authorities".into());
    }
    let contract = trust
        .searches
        .get(profile)
        .ok_or("search profile is not pinned")?;
    let settings = &contract.settings;
    let rules = &contract.rules;
    let prefix = input.prefix(profile);
    let root = transcript(events, &trust.coordinator, &trust.entry, &prefix)?;
    if root.tool.is_some() {
        return Err("unexpected coordinator tool evidence".into());
    }
    let mut grouped = BTreeMap::<Principal, Vec<Signed<Event>>>::new();
    for event in root.upstream {
        grouped.entry(event.author).or_default().push(event.clone());
    }
    let solver_events = grouped
        .remove(&trust.solver.principal)
        .ok_or("missing Yices query transcript")?;
    let checker_events = grouped
        .remove(&trust.checker.principal)
        .ok_or("missing PVS query transcript")?;
    let mut lowering = Lowering {
        bundle: Bundle::default(),
        policy: Vec::new(),
    };
    let mut root_providers = BTreeMap::new();
    let Input {
        context,
        theorem,
        source,
    } = input;
    let [sxml, tail @ ..] = &root.row[prefix.len()..] else {
        return Err("missing SAL SXML workflow result".into());
    };
    let sal_events = grouped
        .remove(&trust.sal.principal)
        .ok_or("missing SAL export transcript")?;
    let exported = transcript(
        &sal_events,
        &trust.sal,
        &trust.export_stage.export,
        &[context.into(), theorem.into(), source.into()],
    )?;
    if !exported.upstream.is_empty()
        || exported.request.author != trust.coordinator.principal
        || exported.row != &root.row[1..5]
    {
        return Err("SAL export does not match the coordinator's model".into());
    }
    let Some(ToolEvidence::Sal { claim, report }) = exported.tool else {
        return Err("missing SAL export attestation".into());
    };
    if claim.author != trust.sal.principal
        || claim.value != sal_atom(context, theorem, source, report)?
        || report.sxml != *sxml
        || report.native_export.stdout != *sxml
    {
        return Err("SAL attestation does not bind the source, theorem and exported SXML".into());
    }
    if report.execution_id != trust.sal_execution_id {
        return Err("SAL execution does not match the pinned tool configuration".into());
    }
    crate::sal::check_export(report, context, theorem)?;
    let imported = crate::sal::import(sxml)?;
    if imported.context != context || imported.property != theorem {
        return Err("SXML context or theorem differs from the pinned SAL request".into());
    }
    let signed = lowering.external(claim)?;
    let proof = lowering.query(
        &exported,
        &trust.sal,
        &BTreeMap::from([(
            fact(&trust.export_stage.provider, exported.row.clone()),
            signed,
        )]),
    )?;
    root_providers.insert(fact(&trust.export_stage.route, exported.row.clone()), proof);
    let model_source = sxml.as_str();
    let model = imported.model;
    let sal = VerifiedSal {
        context: context.into(),
        module: imported.module,
        theorem: theorem.into(),
        source_hash: hash(source),
        sxml_hash: hash(sxml),
        sxml: sxml.clone(),
        model_check: "proved".into(),
    };
    if !grouped.is_empty() {
        return Err("unexpected upstream workflow authority".into());
    }
    let [candidate, report, receipt] = tail else {
        return Err("wrong analysis answer arity".into());
    };
    let search = transcript(
        &solver_events,
        &trust.solver,
        &trust.search_stage.export,
        &[profile.into(), model_source.into()],
    )?;
    let replay = transcript(
        &checker_events,
        &trust.checker,
        &trust.replay_stage.export,
        &[model_source.into(), candidate.clone()],
    )?;
    if !search.upstream.is_empty()
        || !replay.upstream.is_empty()
        || search.request.author != trust.coordinator.principal
        || replay.request.author != trust.coordinator.principal
        || search.row != &[profile, model_source, candidate.as_str()]
        || replay.row
            != &[
                model_source,
                candidate.as_str(),
                report.as_str(),
                receipt.as_str(),
            ]
    {
        return Err("workflow calls and answers do not share the same model and candidate".into());
    }

    let Some(ToolEvidence::Search {
        claim: yices,
        report: search_report,
        trace,
    }) = search.tool
    else {
        return Err("missing Yices search attestation".into());
    };
    if yices.author != trust.solver.principal
        || yices.value != search_atom(profile, model_source, candidate, search_report, id(trace)?)?
        || search_report.model_id != hex(&id(&model.file)?)
        || search_report.program_id != hex(&id(rules)?)
        || search_report.contract_id != hex(&id(contract)?)
        || serde_json::to_string(&search_report.conclusion)? != *candidate
    {
        return Err("Yices search attestation does not bind the expected workflow".into());
    }

    let conclusion: Conclusion = serde_json::from_str(candidate)?;
    match (&conclusion, settings.algorithm) {
        (
            Conclusion::Candidate {
                invariant: Some(_),
                k: None,
                ..
            },
            workflow::Algorithm::Pdr,
        )
        | (
            Conclusion::Candidate {
                invariant: None,
                k: Some(_),
                ..
            },
            workflow::Algorithm::KInduction,
        ) => {}
        _ => return Err("workflow did not return a candidate for the requested algorithm".into()),
    }
    validate_search_trace(trace, rules, search_report, settings)?;
    let final_step = trace.last().ok_or("missing final search decision")?;
    match &conclusion {
        Conclusion::Candidate {
            invariant: Some(invariant),
            ..
        } => {
            let frame = final_step
                .derivations
                .iter()
                .find(|(f, _)| f.predicate == "next")
                .and_then(|(f, _)| f.row.get(2))
                .ok_or("missing final frame")?
                .parse::<usize>()?;
            let clauses = final_step
                .frames
                .get(frame)
                .ok_or("final frame is out of bounds")?;
            if frame == 0 || &crate::model::Expr::all(clauses.clone()) != invariant {
                return Err("candidate invariant does not match the selected Datalog frame".into());
            }
        }
        Conclusion::Candidate { k: Some(k), .. } => {
            let step = workflow::induction_obligations(&model, *k)?
                .pop()
                .ok_or("missing induction step")?
                .1;
            if !final_step.derivations.iter().any(|(fact,_)|
                fact.predicate=="make_query" && matches!(fact.row.as_slice(),[purpose,id] if purpose=="step" && final_step.queries.get(id)==Some(&step)))
            {
                return Err("candidate induction bound does not match the final Datalog query".into());
            }
        }
        _ => return Err("invalid workflow candidate".into()),
    }
    let (source, obligations) =
        workflow::reconstruct(&model, &conclusion)?.ok_or("missing PVS obligations")?;
    let checked: Replay = serde_json::from_str(report)?;
    if checked.execution_id != trust.pvs_execution_id {
        return Err("PVS execution does not match the pinned tool configuration".into());
    }
    let Some(ToolEvidence::Replay {
        claim: pvs,
        source: actual,
        proof,
    }) = replay.tool
    else {
        return Err("missing PVS replay attestation".into());
    };
    if actual != &source
        || hash(report) != *receipt
        || pvs.author != trust.checker.principal
        || pvs.value != replay_atom(model_source, candidate, receipt, &source, proof)
    {
        return Err("PVS replay attestation does not bind the reconstructed certificate".into());
    }
    validate_replay(&checked, &source, proof, &obligations)?;

    let yices = lowering.external(yices)?;
    let pvs = lowering.external(pvs)?;
    let solver = lowering.query(
        &search,
        &trust.solver,
        &BTreeMap::from([(
            fact(&trust.search_stage.provider, search.row.clone()),
            yices,
        )]),
    )?;
    let checker = lowering.query(
        &replay,
        &trust.checker,
        &BTreeMap::from([(fact(&trust.replay_stage.provider, replay.row.clone()), pvs)]),
    )?;
    root_providers.insert(fact(&trust.search_stage.route, search.row.clone()), solver);
    root_providers.insert(fact(&trust.replay_stage.route, replay.row.clone()), checker);
    let workflow = lowering.query(&root, &trust.coordinator, &root_providers)?;
    let proof_hash = hex(&digest(proof));
    let goal = atom(
        "verified_sal_theorem",
        [
            sal.context.clone(),
            sal.theorem.clone(),
            sal.source_hash.clone(),
            sal.sxml_hash.clone(),
            profile.into(),
            hex(&id(contract)?),
            hash(candidate),
            proof_hash.clone(),
        ],
    );
    let root = lowering.derive(goal.clone(), &[workflow])?;
    Ok((
        lowering,
        root,
        Verified {
            goal,
            model: hash(model_source),
            candidate: hash(candidate),
            receipt: receipt.clone(),
            proof_hash,
            obligations,
            sal,
        },
    ))
}

impl Certificate {
    pub fn build(
        events: Vec<Signed<Event>>,
        trust: &Trust,
        model: Input<'_>,
        algorithm: &str,
    ) -> Result<Self> {
        let (lowering, root, result) = reconstruct(&events, trust, model, algorithm)?;
        lowering
            .bundle
            .check(root, &result.goal, &lowering.policy)?;
        Ok(Self {
            version: 2,
            events,
            proof: Proof {
                root,
                bundle: lowering.bundle,
            },
        })
    }
    pub fn check(&self, trust: &Trust, model: Input<'_>, algorithm: &str) -> Result<Verified> {
        if self.version != 2 {
            return Err("unsupported workflow certificate version".into());
        }
        let (lowering, root, result) = reconstruct(&self.events, trust, model, algorithm)?;
        if self.proof.root != root {
            return Err("Cyberlogic root does not match the checked workflow".into());
        }
        self.proof
            .bundle
            .check(self.proof.root, &result.goal, &lowering.policy)?;
        Ok(result)
    }
    pub fn read(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 32_000_000 {
            return Err("workflow certificate exceeds size limit".into());
        }
        let mut bytes = bytes;
        let value = ciborium::from_reader(&mut bytes)?;
        if !bytes.is_empty() {
            return Err("trailing bytes in workflow certificate".into());
        }
        Ok(value)
    }
}
