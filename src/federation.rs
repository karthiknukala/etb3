use crate::{
    Result,
    cyberlogic::{self, Formula, Proof, Term},
    datalog::{Completion, Database, Fact, Program, Provider, Row, Source},
    evidence::{Digest, Principal, Signed, Store, encode, hex, id},
};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tonic::{
    Request, Response, Status,
    codegen::tokio_stream::wrappers::ReceiverStream,
    transport::{
        Certificate, Channel, ClientTlsConfig, Endpoint, Identity, Server, ServerTlsConfig,
    },
};

pub mod certificate;
mod tables;

pub mod wire {
    tonic::include_proto!("etb.node.v1");
}
use wire::{
    ArtifactReply, ArtifactRequest, QueryEvent, QueryRequest,
    node_client::NodeClient,
    node_server::{Node, NodeServer},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub endpoint: String,
    pub principal: Principal,
    pub server_ca: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Route {
    pub peer: String,
    pub predicate: String,
    pub inputs: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub query_seconds: u64,
    pub hops: u8,
    pub connect_seconds: u64,
    pub max_events: usize,
    pub inference_steps: usize,
    pub policy_steps: usize,
    pub policy_depth: usize,
    pub table_count: usize,
    pub table_rounds: usize,
    pub table_answers: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderBinding {
    Sal {
        configuration: PathBuf,
    },
    Yices {
        profiles: BTreeMap<String, PathBuf>,
        max_evidence_bytes: usize,
    },
    Pvs {
        configuration: PathBuf,
        workspace: PathBuf,
    },
    Ics {
        configuration: PathBuf,
    },
    Executable {
        configuration: PathBuf,
    },
    Probability {
        program: PathBuf,
        max_steps: usize,
        max_worlds: usize,
    },
}

enum NativeProvider {
    Sal(crate::sal::Configuration),
    Yices {
        profiles: BTreeMap<String, (PathBuf, crate::workflow::SearchContract)>,
        max_evidence_bytes: usize,
    },
    Pvs {
        configuration: crate::providers::pvs::Configuration,
        workspace: PathBuf,
    },
    Ics(crate::providers::ics::Configuration),
    Executable(crate::providers::executable::Configuration),
    Probability {
        program: Program,
        source: String,
        max_steps: usize,
        max_worlds: usize,
    },
}

impl NativeProvider {
    fn inputs(&self) -> usize {
        match self {
            Self::Sal(_) => 3,
            Self::Yices { .. } | Self::Pvs { .. } => 2,
            Self::Ics(_) | Self::Probability { .. } => 1,
            Self::Executable(config) => config.inputs,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub listen: String,
    pub tls_cert: PathBuf,
    pub tls_key: PathBuf,
    pub client_ca: PathBuf,
    pub signing_key: PathBuf,
    pub database: PathBuf,
    pub program: PathBuf,
    pub policy: Vec<Formula>,
    pub exports: BTreeSet<String>,
    pub tabled_exports: BTreeSet<String>,
    pub peers: BTreeMap<String, Peer>,
    pub routes: BTreeMap<String, Route>,
    pub artifact_readers: BTreeSet<Principal>,
    pub request_inputs: BTreeMap<String, usize>,
    pub providers: BTreeMap<String, ProviderBinding>,
    pub limits: Limits,
}
impl Configuration {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path.parent().ok_or("configuration has no parent")?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)?;
        for p in [
            &mut config.tls_cert,
            &mut config.tls_key,
            &mut config.client_ca,
            &mut config.signing_key,
            &mut config.database,
            &mut config.program,
        ] {
            if p.is_relative() {
                *p = base.join(&p);
            }
        }
        for binding in config.providers.values_mut() {
            match binding {
                ProviderBinding::Sal { configuration }
                | ProviderBinding::Ics { configuration }
                | ProviderBinding::Executable { configuration } => {
                    *configuration = base.join(&configuration);
                }
                ProviderBinding::Probability { program, .. } => {
                    *program = base.join(&program);
                }
                ProviderBinding::Yices { profiles, .. } => {
                    for profile in profiles.values_mut() {
                        *profile = base.join(&profile);
                    }
                }
                ProviderBinding::Pvs {
                    configuration,
                    workspace,
                } => {
                    *configuration = base.join(&configuration);
                    *workspace = base.join(&workspace);
                }
            }
        }
        let limits = &config.limits;
        if limits.query_seconds == 0
            || limits.hops == 0
            || limits.connect_seconds == 0
            || limits.max_events == 0
            || limits.inference_steps == 0
            || limits.policy_steps == 0
            || limits.policy_depth == 0
            || limits.table_count == 0
            || limits.table_rounds == 0
            || limits.table_answers == 0
        {
            return Err("node limits must be positive".into());
        }
        for (name, route) in &config.routes {
            if config.providers.contains_key(name) {
                return Err(
                    format!("predicate {name} has both a route and a local provider").into(),
                );
            }
            if !config.peers.contains_key(&route.peer) {
                return Err(format!("route {name} refers to an unconfigured peer").into());
            }
        }
        for peer in config.peers.values_mut() {
            if peer.server_ca.is_relative() {
                peer.server_ca = base.join(&peer.server_ca);
            }
        }
        Ok(config)
    }
    fn load_providers(&self) -> Result<BTreeMap<String, NativeProvider>> {
        self.providers
            .iter()
            .map(|(name, binding)| {
                let provider = match binding {
                    ProviderBinding::Sal { configuration } => {
                        NativeProvider::Sal(crate::sal::Configuration::read(configuration)?)
                    }
                    ProviderBinding::Yices {
                        profiles,
                        max_evidence_bytes,
                    } => {
                        if profiles.is_empty() || *max_evidence_bytes == 0 {
                            return Err(
                                "Yices binding requires profiles and a positive evidence limit"
                                    .into(),
                            );
                        }
                        let profiles = profiles
                            .iter()
                            .map(|(id, path)| {
                                let profile = crate::workflow::Profile::read(path)?;
                                let contract = profile.contract()?;
                                Ok((id.clone(), (profile.yices_library, contract)))
                            })
                            .collect::<Result<BTreeMap<_, _>>>()?;
                        NativeProvider::Yices {
                            profiles,
                            max_evidence_bytes: *max_evidence_bytes,
                        }
                    }
                    ProviderBinding::Pvs {
                        configuration,
                        workspace,
                    } => NativeProvider::Pvs {
                        configuration: crate::providers::pvs::Configuration::read(configuration)?,
                        workspace: workspace.clone(),
                    },
                    ProviderBinding::Probability {
                        program,
                        max_steps,
                        max_worlds,
                    } => {
                        if *max_steps == 0 || *max_worlds == 0 {
                            return Err(
                                "probability inference requires positive step and world limits"
                                    .into(),
                            );
                        }
                        let source = fs::read_to_string(program)?;
                        NativeProvider::Probability {
                            program: Program::parse(&source)?,
                            source,
                            max_steps: *max_steps,
                            max_worlds: *max_worlds,
                        }
                    }
                    ProviderBinding::Ics { configuration } => NativeProvider::Ics(
                        crate::providers::ics::Configuration::read(configuration)?,
                    ),
                    ProviderBinding::Executable { configuration } => NativeProvider::Executable(
                        crate::providers::executable::Configuration::read(configuration)?,
                    ),
                };
                Ok((name.clone(), provider))
            })
            .collect()
    }

    fn identity(&self) -> Result<Identity> {
        Ok(Identity::from_pem(
            fs::read(&self.tls_cert)?,
            fs::read(&self.tls_key)?,
        ))
    }
    pub fn key(&self) -> Result<SigningKey> {
        let seed: [u8; 32] = fs::read(&self.signing_key)?
            .try_into()
            .map_err(|_| "signing key must be exactly 32 raw bytes")?;
        Ok(SigningKey::from_bytes(&seed))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ask {
    pub audience: Principal,
    pub predicate: String,
    pub prefix: Row,
    pub deadline: u64,
    pub hops: u8,
    pub proof: Option<Proof>,
    pub nonce: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Answer {
        row: Row,
        derivation: Vec<(Fact, Source)>,
    },
    Upstream {
        events: Vec<Signed<Event>>,
    },
    TableSummary {
        tables: usize,
        rounds: usize,
    },
    Context {
        ask: Vec<u8>,
        authorization: Vec<u8>,
    },
    Tool {
        evidence: Box<certificate::ToolEvidence>,
    },
    Done(Completion),
    Incomplete(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub request: Digest,
    pub sequence: u64,
    pub policy: Digest,
    pub program: Digest,
    pub reply: Reply,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fetch {
    pub audience: Principal,
    pub digest: Digest,
    pub deadline: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn nonce() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    epoch.wrapping_add(u128::from(SEQUENCE.fetch_add(1, Ordering::Relaxed)))
        ^ (u128::from(std::process::id()) << 64)
}
fn fresh(deadline: u64, limits: &Limits) -> bool {
    let current = now();
    (current..=current.saturating_add(limits.query_seconds)).contains(&deadline)
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() > 4_000_000 {
        return Err("message exceeds size limit".into());
    }
    let mut bytes = bytes;
    let value = ciborium::from_reader(&mut bytes)?;
    if !bytes.is_empty() {
        return Err("trailing bytes in message".into());
    }
    Ok(value)
}

pub fn authorization(principal: Principal, predicate: &str) -> Formula {
    Formula::Atom(
        "may_query".into(),
        vec![
            Term::Symbol(hex(&principal)),
            Term::Symbol(predicate.into()),
        ],
    )
}

struct Service {
    config: Arc<Configuration>,
    providers: Arc<BTreeMap<String, NativeProvider>>,
    key: SigningKey,
    program: Program,
    program_id: Digest,
    policy_id: Digest,
}
impl Service {
    fn table_node(&self) -> tables::LocalNode {
        tables::LocalNode {
            config: self.config.clone(),
            key: self.key.clone(),
            program: self.program.clone(),
            program_id: self.program_id,
            policy_id: self.policy_id,
        }
    }
}
#[tonic::async_trait]
impl Node for Service {
    type QueryStream = ReceiverStream<std::result::Result<QueryEvent, Status>>;

    async fn query(
        &self,
        request: Request<QueryRequest>,
    ) -> std::result::Result<Response<Self::QueryStream>, Status> {
        let ask: Signed<Ask> = decode(&request.into_inner().signed_query)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        ask.verify("query")
            .map_err(|_| Status::unauthenticated("bad query signature"))?;
        if ask.value.audience != self.key.verifying_key().to_bytes()
            || !fresh(ask.value.deadline, &self.config.limits)
            || ask.value.hops > self.config.limits.hops
        {
            return Err(Status::permission_denied(
                "query audience, deadline or hop limit",
            ));
        }
        if !self.config.exports.contains(&ask.value.predicate) {
            return Err(Status::permission_denied("relation is not exported"));
        }
        let goal = authorization(ask.author, &ask.value.predicate);
        let policy = self.config.policy.clone();
        let proof = ask.value.proof.clone();
        let limits = self.config.limits.clone();
        let authorization = tokio::task::spawn_blocking(move || -> Result<Option<Proof>> {
            match proof {
                Some(proof) => {
                    proof.bundle.check(proof.root, &goal, &policy)?;
                    Ok(Some(proof))
                }
                None => cyberlogic::search(
                    &cyberlogic::Query {
                        goal,
                        policy,
                        attestations: Vec::new(),
                    },
                    limits.policy_steps,
                    limits.policy_depth,
                ),
            }
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
        .map_err(|_| Status::permission_denied("invalid Cyberlogic authorization proof"))?
        .ok_or_else(|| {
            Status::permission_denied("Cyberlogic policy did not authorize the query")
        })?;
        let context = Reply::Context {
            ask: encode(&ask).map_err(|e| Status::internal(e.to_string()))?,
            authorization: encode(&authorization).map_err(|e| Status::internal(e.to_string()))?,
        };
        let request = id(&ask).map_err(|e| Status::internal(e.to_string()))?;
        if let Some(inputs) = self.config.request_inputs.get(&ask.value.predicate)
            && ask.value.prefix.len() != *inputs
        {
            return Err(Status::invalid_argument(
                "query requires exactly the configured input arguments",
            ));
        }
        let program_id = self.program_id;
        let policy_id = self.policy_id;
        let key = self.key.clone();
        let config = self.config.clone();
        let providers = self.providers.clone();
        let program = self.program.clone();
        let table_node = self.table_node();
        let (sender, receiver) = tokio::sync::mpsc::channel(16);
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let replies = if config.tabled_exports.contains(&ask.value.predicate) {
                table_node
                    .evaluate(&ask, request, &runtime)
                    .unwrap_or_else(|e| vec![Reply::Incomplete(e.to_string())])
            } else {
                let mut db = Database::default();
                if config.request_inputs.contains_key(&ask.value.predicate) {
                    db.input("request", ask.value.prefix.clone());
                }
                let mut provider = Remote {
                    config: &config,
                    providers: &providers,
                    key: &key,
                    runtime,
                    deadline: ask.value.deadline,
                    hops: ask.value.hops,
                    upstream: Vec::new(),
                    evidence: Vec::new(),
                };
                let completion = program.run(&mut db, &mut provider, config.limits.inference_steps);
                match completion {
                    Ok(status) => {
                        let mut replies: Vec<_> = db
                            .rows(&ask.value.predicate)
                            .filter(|row| row.starts_with(&ask.value.prefix))
                            .map(|row| Reply::Answer {
                                row: row.clone(),
                                derivation: derivation(&db, &ask.value.predicate, row),
                            })
                            .collect();
                        if !provider.upstream.is_empty() {
                            replies.push(Reply::Upstream {
                                events: provider.upstream,
                            });
                        }
                        replies.extend(provider.evidence.into_iter().map(|evidence| Reply::Tool {
                            evidence: Box::new(evidence),
                        }));
                        replies.push(Reply::Done(status));
                        replies
                    }
                    Err(e) => vec![Reply::Incomplete(e.to_string())],
                }
            };
            for (sequence, reply) in std::iter::once(context).chain(replies).enumerate() {
                let message = Signed::new(
                    Event {
                        request,
                        sequence: sequence as u64,
                        program: program_id,
                        policy: policy_id,
                        reply,
                    },
                    &key,
                    "query-event",
                )
                .and_then(|event| encode(&event));
                if sender
                    .blocking_send(
                        message
                            .map(|signed_event| QueryEvent { signed_event })
                            .map_err(|e| Status::internal(e.to_string())),
                    )
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(receiver)))
    }

    async fn table(
        &self,
        request: Request<wire::TableRequest>,
    ) -> std::result::Result<Response<wire::TableReply>, Status> {
        let round: Signed<tables::Round> = decode(&request.into_inner().round)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let node = self.table_node();
        let response = tokio::task::spawn_blocking(move || node.round(round))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let signed_round = encode(&response).map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(wire::TableReply { signed_round }))
    }

    async fn artifact(
        &self,
        request: Request<ArtifactRequest>,
    ) -> std::result::Result<Response<ArtifactReply>, Status> {
        let ask: Signed<Fetch> = decode(&request.into_inner().signed_request)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        ask.verify("artifact-request")
            .map_err(|_| Status::unauthenticated("bad request signature"))?;
        if ask.value.audience != self.key.verifying_key().to_bytes()
            || !fresh(ask.value.deadline, &self.config.limits)
            || !self.config.artifact_readers.contains(&ask.author)
        {
            return Err(Status::permission_denied("artifact access denied"));
        }
        let path = self.config.database.clone();
        let content = tokio::task::spawn_blocking(move || Store::open(path)?.get(ask.value.digest))
            .await
            .map_err(|e| Status::internal(e.to_string()))?
            .map_err(|_| Status::not_found("artifact unavailable"))?;
        Ok(Response::new(ArtifactReply { content }))
    }
}

fn derivation(db: &Database, predicate: &str, row: &Row) -> Vec<(Fact, Source)> {
    let mut pending = vec![Fact {
        predicate: predicate.into(),
        row: row.clone(),
    }];
    let mut seen = BTreeSet::new();
    let mut proof = Vec::new();
    while let Some(fact) = pending.pop() {
        if !seen.insert(fact.clone()) {
            continue;
        }
        if let Some(source) = db
            .relations
            .get(&fact.predicate)
            .and_then(|r| r.get(&fact.row))
        {
            pending.extend(source.premises().iter().cloned());
            proof.push((fact, source.clone()));
        }
    }
    proof
}

struct Remote<'a> {
    config: &'a Configuration,
    providers: &'a BTreeMap<String, NativeProvider>,
    key: &'a SigningKey,
    runtime: tokio::runtime::Handle,
    deadline: u64,
    hops: u8,
    upstream: Vec<Signed<Event>>,
    evidence: Vec<certificate::ToolEvidence>,
}
impl Provider for Remote<'_> {
    fn inputs(&self, predicate: &str) -> Option<usize> {
        self.providers
            .get(predicate)
            .map(NativeProvider::inputs)
            .or_else(|| self.config.routes.get(predicate).map(|r| r.inputs))
    }
    fn invoke(&mut self, predicate: &str, inputs: &[String]) -> Result<Vec<Row>> {
        match self.providers.get(predicate) {
            Some(NativeProvider::Sal(config)) => {
                let report = crate::sal::export(config, &inputs[0], &inputs[1], &inputs[2])?;
                let store = Store::open(&self.config.database)?;
                store.put(inputs[2].as_bytes())?;
                store.put(report.sxml.as_bytes())?;
                let sxml = report.sxml.clone();
                self.evidence.push(certificate::ToolEvidence::sal_export(
                    self.key, &inputs[0], &inputs[1], &inputs[2], report,
                )?);
                return Ok(vec![vec![sxml]]);
            }
            Some(NativeProvider::Yices {
                profiles,
                max_evidence_bytes,
            }) => {
                let (library, contract) = profiles
                    .get(&inputs[0])
                    .ok_or("unknown named search profile")?;
                let model = crate::sal::import(&inputs[1])?.model;
                let store = Store::open(&self.config.database)?;
                let mut trace = Vec::new();
                let mut trace_bytes = 0;
                let mut trace_error = None;
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let result = crate::workflow::run(&model, library, contract, &cancelled, |step| {
                    if trace_error.is_some() {
                        return;
                    }
                    let length = encode(&step).map(|bytes| bytes.len());
                    match length {
                        Ok(length) if length <= max_evidence_bytes.saturating_sub(trace_bytes) => {
                            trace_bytes += length;
                            trace.push(step);
                        }
                        Ok(_) => {
                            trace_error =
                                Some("Yices evidence trace exceeds the configured limit".into())
                        }
                        Err(error) => trace_error = Some(error),
                    }
                    if trace_error.is_some() {
                        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                })?;
                if let Some(error) = trace_error {
                    return Err(error);
                }
                store.put(&encode(&trace)?)?;
                let value = serde_json::to_string(&result.conclusion)?;
                let evidence = certificate::ToolEvidence::search(
                    self.key, &inputs[0], &inputs[1], &value, result, trace,
                )?;
                self.evidence.push(evidence);
                return Ok(vec![vec![value]]);
            }
            Some(NativeProvider::Pvs {
                configuration,
                workspace,
            }) => {
                let model = crate::sal::import(&inputs[0])?.model;
                let candidate = serde_json::from_str(&inputs[1])?;
                let Some((source, obligations)) = crate::workflow::reconstruct(&model, &candidate)?
                else {
                    let message =
                        serde_json::json!({"verified":false,"status":"not_applicable"}).to_string();
                    let store = Store::open(&self.config.database)?;
                    let receipt = store.put(message.as_bytes())?;
                    return Ok(vec![vec![message, hex(&receipt)]]);
                };
                let report =
                    crate::providers::pvs::replay(configuration, workspace, &source, &obligations)?;
                let bytes = serde_json::to_vec(&report)?;
                let store = Store::open(&self.config.database)?;
                let report_id = store.put(&bytes)?;
                if report.verified {
                    let saved = fs::read(
                        report
                            .proof_file
                            .as_ref()
                            .ok_or("verified replay has no proof file")?,
                    )?;
                    self.evidence.push(certificate::ToolEvidence::replay(
                        self.key,
                        &inputs[0],
                        &inputs[1],
                        &hex(&report_id),
                        &source,
                        &saved,
                    )?);
                }
                return Ok(vec![vec![serde_json::to_string(&report)?, hex(&report_id)]]);
            }
            Some(NativeProvider::Probability {
                program,
                source,
                max_steps,
                max_worlds,
            }) => {
                let report = program.probabilities(&inputs[0], *max_steps, *max_worlds)?;
                Store::open(&self.config.database)?.put(&serde_json::to_vec(&report)?)?;
                let rows = report
                    .answers
                    .iter()
                    .map(|answer| {
                        Ok(vec![
                            serde_json::to_string(&answer.row)?,
                            answer.probability.to_string(),
                        ])
                    })
                    .collect::<Result<Vec<_>>>()?;
                self.evidence.push(certificate::ToolEvidence::probability(
                    self.key, &inputs[0], source, report,
                )?);
                return Ok(rows);
            }
            Some(NativeProvider::Ics(config)) => {
                let report = config.run(&inputs[0])?;
                let bytes = serde_json::to_vec(&report)?;
                Store::open(&self.config.database)?.put(&bytes)?;
                return Ok(vec![vec![report.status.clone(), String::from_utf8(bytes)?]]);
            }
            Some(NativeProvider::Executable(config)) => {
                return config.query(predicate, inputs);
            }
            None => {}
        }
        let route = self
            .config
            .routes
            .get(predicate)
            .ok_or("unknown remote route")?;
        if self.hops == 0 || !fresh(self.deadline, &self.config.limits) {
            return Err("remote query budget exhausted".into());
        }
        let peer = self
            .config
            .peers
            .get(&route.peer)
            .ok_or("remote peer not configured")?;
        let ask = Ask {
            audience: peer.principal,
            predicate: route.predicate.clone(),
            prefix: inputs.to_vec(),
            deadline: self.deadline,
            hops: self.hops - 1,
            proof: None,
            nonce: nonce(),
        };
        let events = self
            .runtime
            .block_on(query(self.config, peer, self.key, ask))?;
        let mut rows = Vec::new();
        for event in &events {
            match &event.value.reply {
                Reply::Answer { row, .. } if row.starts_with(inputs) => {
                    rows.push(row[inputs.len()..].to_vec())
                }
                Reply::Answer { .. } => {
                    return Err("remote answer does not match requested bindings".into());
                }
                Reply::Done(Completion::Budget) => {
                    return Err("remote inference budget exhausted".into());
                }
                Reply::Incomplete(reason) => return Err(reason.clone().into()),
                _ => {}
            }
        }
        self.upstream.extend(events);
        Ok(rows)
    }
}

async fn connect(config: &Configuration, peer: &Peer) -> Result<NodeClient<Channel>> {
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(fs::read(&peer.server_ca)?))
        .identity(config.identity()?);
    let channel = Endpoint::from_shared(peer.endpoint.clone())?
        .tls_config(tls)?
        .connect_timeout(Duration::from_secs(config.limits.connect_seconds))
        .connect()
        .await?;
    Ok(NodeClient::new(channel))
}
pub async fn query(
    config: &Configuration,
    peer: &Peer,
    key: &SigningKey,
    ask: Ask,
) -> Result<Vec<Signed<Event>>> {
    let seconds = ask
        .deadline
        .saturating_sub(now())
        .min(config.limits.query_seconds);
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut client = connect(config, peer).await?;
        let ask = Signed::new(ask, key, "query")?;
        let hash = id(&ask)?;
        let mut stream = client
            .query(QueryRequest {
                signed_query: encode(&ask)?,
            })
            .await?
            .into_inner();
        let mut events = Vec::new();
        let mut ended = false;
        while let Some(message) = stream.message().await? {
            if ended {
                return Err("remote data received after completion".into());
            }
            let event: Signed<Event> = decode(&message.signed_event)?;
            event.verify("query-event")?;
            if event.author != peer.principal
                || event.value.request != hash
                || event.value.sequence != events.len() as u64
            {
                return Err("remote response identity or sequence mismatch".into());
            }
            if events.len() >= config.limits.max_events {
                return Err("remote event limit exceeded".into());
            }
            ended = matches!(event.value.reply, Reply::Done(_) | Reply::Incomplete(_));
            events.push(event);
        }
        if !ended {
            return Err("remote stream ended without completion".into());
        }
        Ok(events)
    })
    .await?
}

pub async fn cli_query(
    config: &Configuration,
    peer: &str,
    predicate: String,
    prefix: Row,
) -> Result<Vec<Signed<Event>>> {
    let peer = config.peers.get(peer).ok_or("unknown peer")?;
    query(
        config,
        peer,
        &config.key()?,
        Ask {
            audience: peer.principal,
            predicate,
            prefix,
            deadline: now().saturating_add(config.limits.query_seconds),
            hops: config.limits.hops,
            proof: None,
            nonce: nonce(),
        },
    )
    .await
}
pub async fn serve(path: &Path) -> Result<()> {
    let config = Arc::new(Configuration::read(path)?);
    let key = config.key()?;
    let source = fs::read_to_string(&config.program)?;
    let program_id = id(&source)?;
    let policy_id = id(&config.policy)?;
    let program = Program::parse(&source)?;
    for name in &config.tabled_exports {
        if !config.exports.contains(name) {
            return Err(format!("tabled predicate {name} must be exported").into());
        }
        let relevant = program.relevant(name).0;
        if !relevant.monotone() {
            return Err(format!("tabled predicate {name} requires positive monotone rules; query completed tables from a stratified consumer").into());
        }
        if relevant.clauses.iter().any(|c| {
            c.body
                .iter()
                .any(|a| config.providers.contains_key(&a.predicate))
        }) {
            return Err(
                format!("tabled predicate {name} depends on a native tool operation").into(),
            );
        }
    }
    let providers = Arc::new(config.load_providers()?);
    let tls = ServerTlsConfig::new()
        .identity(config.identity()?)
        .client_ca_root(Certificate::from_pem(fs::read(&config.client_ca)?));
    let addr = config.listen.parse()?;
    eprintln!(
        "ETB node {} listening on {addr}",
        hex(&key.verifying_key().to_bytes())
    );
    Server::builder()
        .tls_config(tls)?
        .add_service(NodeServer::new(Service {
            config,
            providers,
            key,
            program,
            program_id,
            policy_id,
        }))
        .serve(addr)
        .await?;
    Ok(())
}
