//! Query-scoped, coordinator-driven fixed points over authenticated remote calls.
use super::*;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Call {
    session: Digest,
    coordinator: Principal,
    audience: Principal,
    predicate: String,
    prefix: Row,
    deadline: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Answer {
    call: Digest,
    row: Row,
    derivation: Vec<(Fact, Source)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Round {
    call: Signed<Call>,
    inputs: Vec<Signed<Answer>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Delta {
    request: Digest,
    program: Digest,
    policy: Digest,
    demands: Vec<Signed<Call>>,
    answers: Vec<Signed<Answer>>,
}

pub(super) struct LocalNode {
    pub config: Arc<Configuration>,
    pub key: SigningKey,
    pub program: Program,
    pub program_id: Digest,
    pub policy_id: Digest,
}

impl LocalNode {
    pub(super) fn round(&self, signed: Signed<Round>) -> Result<Signed<Delta>> {
        signed.verify("table-round-request")?;
        let request = id(&signed)?;
        let round = signed.value;
        let call = &round.call;
        call.verify("table-call")?;
        let g = &call.value;
        let principal = self.key.verifying_key().to_bytes();
        if signed.author != g.coordinator
            || (signed.author != principal
                && !self
                    .config
                    .peers
                    .values()
                    .any(|p| p.principal == signed.author))
            || g.audience != principal
            || !fresh(g.deadline, &self.config.limits)
            || !self.config.exports.contains(&g.predicate)
            || !self.config.tabled_exports.contains(&g.predicate)
            || self
                .config
                .request_inputs
                .get(&g.predicate)
                .is_some_and(|&n| g.prefix.len() != n)
        {
            return Err("table call rejected by audience, deadline or export configuration".into());
        }
        let goal = authorization(call.author, &g.predicate);
        let query = cyberlogic::Query {
            goal,
            policy: self.config.policy.clone(),
            attestations: Vec::new(),
        };
        if cyberlogic::search(
            &query,
            self.config.limits.policy_steps,
            self.config.limits.policy_depth,
        )?
        .is_none()
        {
            return Err("table call not authorized".into());
        }
        let call_id = id(call)?;
        let delta = self.pass(g, call_id, request, round.inputs)?;
        Signed::new(delta, &self.key, "table-round")
    }

    fn pass(
        &self,
        goal: &Call,
        call: Digest,
        request: Digest,
        inputs: Vec<Signed<Answer>>,
    ) -> Result<Delta> {
        if !fresh(goal.deadline, &self.config.limits) {
            return Err("table evaluation deadline reached".into());
        }
        let mut indexed = BTreeMap::<Digest, Vec<Signed<Answer>>>::new();
        if inputs.len() > self.config.limits.table_answers {
            return Err("table input limit reached".into());
        }
        for input in inputs {
            indexed.entry(input.value.call).or_default().push(input);
        }
        let mut provider = TableProvider {
            node: self,
            goal,
            inputs: indexed,
            demands: BTreeMap::new(),
        };
        let mut db = Database::default();
        if self.config.request_inputs.contains_key(&goal.predicate) {
            db.input("request", goal.prefix.clone());
        }
        let (program, indices) = self.program.relevant(&goal.predicate);
        if program.run(&mut db, &mut provider, self.config.limits.inference_steps)?
            != Completion::Complete
        {
            return Err("local table inference budget reached".into());
        }
        let mut answers = Vec::new();
        for row in db
            .rows(&goal.predicate)
            .filter(|r| r.starts_with(&goal.prefix))
        {
            if answers.len() >= self.config.limits.table_answers {
                return Err("table answer limit reached".into());
            }
            let mut provenance = derivation(&db, &goal.predicate, row);
            for (_, source) in &mut provenance {
                source.remap(&indices);
            }
            let answer = Answer {
                call,
                row: row.clone(),
                derivation: provenance,
            };
            answers.push(Signed::new(answer, &self.key, "table-answer")?);
        }
        Ok(Delta {
            request,
            program: self.program_id,
            policy: self.policy_id,
            demands: provider.demands.into_values().collect(),
            answers,
        })
    }

    pub(super) fn evaluate(
        &self,
        ask: &Signed<Ask>,
        session: Digest,
        runtime: &tokio::runtime::Handle,
    ) -> Result<Vec<Reply>> {
        let root = Call {
            session,
            coordinator: ask.value.audience,
            audience: ask.value.audience,
            predicate: ask.value.predicate.clone(),
            prefix: ask.value.prefix.clone(),
            deadline: ask.value.deadline,
        };
        let mut tables = BTreeMap::from([(session, Table::default())]);
        let mut snapshots = BTreeMap::new();
        let mut dependents = BTreeMap::<Digest, BTreeSet<Digest>>::new();
        let mut pending = BTreeSet::from([session]);
        let mut rounds = 0;
        while let Some(current) = pending.pop_first() {
            if rounds >= self.config.limits.table_rounds
                || !fresh(root.deadline, &self.config.limits)
            {
                return Err("distributed table budget or deadline reached".into());
            }
            rounds += 1;
            let entry = &tables[&current];
            let mut inputs = Vec::new();
            for dep in &entry.dependencies {
                for answer in tables[dep].answers.values() {
                    if inputs.len() >= self.config.limits.table_answers {
                        return Err("table input limit reached".into());
                    }
                    inputs.push(answer.clone());
                }
            }
            let (author, delta) = if let Some(call) = &entry.call {
                let round = Signed::new(
                    Round {
                        call: call.clone(),
                        inputs,
                    },
                    &self.key,
                    "table-round-request",
                )?;
                if call.value.audience == root.audience {
                    let delta = self.round(round)?;
                    (root.audience, delta.value)
                } else {
                    let peer = self
                        .config
                        .peers
                        .values()
                        .find(|p| p.principal == call.value.audience)
                        .ok_or("coordinator has no route to demanded principal")?;
                    let delta =
                        runtime.block_on(fetch_round(&self.config, peer, round, root.deadline))?;
                    (peer.principal, delta)
                }
            } else {
                (root.audience, self.pass(&root, current, current, inputs)?)
            };
            if snapshots
                .insert(author, (delta.program, delta.policy))
                .is_some_and(|old| old != (delta.program, delta.policy))
            {
                return Err("node changed its program or policy during table evaluation".into());
            }
            for call in delta.demands {
                call.verify("table-call")?;
                if call.author != author
                    || call.value.session != session
                    || call.value.coordinator != root.coordinator
                    || call.value.deadline != root.deadline
                {
                    return Err("remote demand does not belong to this table evaluation".into());
                }
                let hash = id(&call)?;
                if !tables.contains_key(&hash) {
                    if tables.len() >= self.config.limits.table_count {
                        return Err("distributed table count limit reached".into());
                    }
                    tables.insert(
                        hash,
                        Table {
                            call: Some(call),
                            ..Table::default()
                        },
                    );
                    pending.insert(hash);
                }
                dependents.entry(hash).or_default().insert(current);
                let entry = tables.get_mut(&current).ok_or("missing parent table")?;
                if entry.dependencies.insert(hash) && !tables[&hash].answers.is_empty() {
                    pending.insert(current);
                }
            }
            let entry = tables.get_mut(&current).ok_or("missing table")?;
            let prefix = entry
                .call
                .as_ref()
                .map_or(&root.prefix, |c| &c.value.prefix);
            let mut changed = false;
            for answer in delta.answers {
                answer.verify("table-answer")?;
                if answer.author != author
                    || answer.value.call != current
                    || !answer.value.row.starts_with(prefix)
                {
                    return Err("answer does not match its table".into());
                }
                if !entry.answers.contains_key(&answer.value.row) {
                    if entry.answers.len() >= self.config.limits.table_answers {
                        return Err("table answer limit reached".into());
                    }
                    entry.answers.insert(answer.value.row.clone(), answer);
                    changed = true;
                }
            }
            if changed && let Some(readers) = dependents.get(&current) {
                pending.extend(readers);
            }
        }
        let mut replies: Vec<_> = tables[&session]
            .answers
            .values()
            .map(|answer| Reply::Answer {
                row: answer.value.row.clone(),
                derivation: answer.value.derivation.clone(),
            })
            .collect();
        replies.push(Reply::TableSummary {
            tables: tables.len(),
            rounds,
        });
        replies.push(Reply::Done(Completion::Complete));
        Ok(replies)
    }
}

#[derive(Default)]
struct Table {
    call: Option<Signed<Call>>,
    dependencies: BTreeSet<Digest>,
    answers: BTreeMap<Row, Signed<Answer>>,
}

struct TableProvider<'a> {
    node: &'a LocalNode,
    goal: &'a Call,
    inputs: BTreeMap<Digest, Vec<Signed<Answer>>>,
    demands: BTreeMap<Digest, Signed<Call>>,
}

impl Provider for TableProvider<'_> {
    fn complete(&self) -> bool {
        false
    }
    fn inputs(&self, predicate: &str) -> Option<usize> {
        self.node.config.routes.get(predicate).map(|r| r.inputs)
    }

    fn invoke(&mut self, predicate: &str, inputs: &[String]) -> Result<Vec<Row>> {
        let route = &self.node.config.routes[predicate];
        let peer = self
            .node
            .config
            .peers
            .get(&route.peer)
            .ok_or("table route peer not configured")?;
        let call = Signed::new(
            Call {
                session: self.goal.session,
                coordinator: self.goal.coordinator,
                audience: peer.principal,
                predicate: route.predicate.clone(),
                prefix: inputs.to_vec(),
                deadline: self.goal.deadline,
            },
            &self.node.key,
            "table-call",
        )?;
        let hash = id(&call)?;
        if self.demands.len() >= self.node.config.limits.table_count
            && !self.demands.contains_key(&hash)
        {
            return Err("local table demand limit reached".into());
        }
        self.demands.insert(hash, call);
        self.inputs
            .get(&hash)
            .into_iter()
            .flatten()
            .map(|answer| {
                answer.verify("table-answer")?;
                if answer.author != peer.principal || !answer.value.row.starts_with(inputs) {
                    return Err("remote table input does not match route or bound arguments".into());
                }
                Ok(answer.value.row[inputs.len()..].to_vec())
            })
            .collect()
    }
}

async fn fetch_round(
    config: &Configuration,
    peer: &Peer,
    round: Signed<Round>,
    deadline: u64,
) -> Result<Delta> {
    let timeout = Duration::from_secs(
        deadline
            .saturating_sub(now())
            .min(config.limits.query_seconds),
    );
    tokio::time::timeout(timeout, async {
        let request = id(&round)?;
        let mut client = connect(config, peer).await?;
        let reply = client
            .table(wire::TableRequest {
                round: encode(&round)?,
            })
            .await?
            .into_inner();
        let response: Signed<Delta> = decode(&reply.signed_round)?;
        response.verify("table-round")?;
        if response.author != peer.principal || response.value.request != request {
            return Err("wrong table round identity".into());
        }
        Ok(response.value)
    })
    .await?
}
