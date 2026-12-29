use crate::{
    Result,
    evidence::{Operation, Store, digest, hex, id},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub program: std::path::PathBuf,
    pub arguments: Vec<String>,
    pub environment: std::collections::BTreeMap<String, String>,
    pub components: Vec<std::path::PathBuf>,
    pub strategy: String,
    pub strategies: std::collections::BTreeMap<String, String>,
    pub command_wait_seconds: u64,
    pub command_limit_seconds: u64,
    pub replay_limit_seconds: u64,
    pub poll_interval_ms: u64,
    pub max_polls: usize,
}

impl Configuration {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let base = path.parent().ok_or("PVS configuration has no parent")?;
        let mut config: Self = serde_json::from_slice(&fs::read(&path)?)?;
        config.program = base.join(&config.program);
        fs::metadata(&config.program)?;
        for component in &mut config.components {
            *component = base.join(&component).canonicalize()?;
        }
        if config.strategy.trim().is_empty()
            || config.command_wait_seconds == 0
            || config.command_limit_seconds < config.command_wait_seconds
            || config.replay_limit_seconds == 0
            || config.poll_interval_ms == 0
            || config.max_polls == 0
        {
            return Err("invalid PVS replay strategy or timing configuration".into());
        }
        Ok(config)
    }

    pub fn execution_id(&self) -> Result<String> {
        let components = std::iter::once(&self.program)
            .chain(&self.components)
            .map(|file| Ok(digest(&fs::read(file)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(hex(&id(&(self, components))?))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Replay {
    pub source_hash: String,
    pub execution_id: String,
    pub verified: bool,
    pub obligations: Vec<String>,
    pub tccs: Vec<String>,
    pub transcript: Vec<(String, Value)>,
    pub proof_file: Option<String>,
    pub proof_hash: Option<String>,
}

pub struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    sequence: u64,
}

impl Session {
    pub fn open(config: &Configuration, work: &Path) -> Result<Self> {
        let mut child = Command::new(&config.program)
            .args(&config.arguments)
            .current_dir(work)
            .env_clear()
            .envs(&config.environment)
            .env("PVS_AGENT_RECOVERY_DIR", work.join("recovery"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let input = child.stdin.take().ok_or("PVS stdin unavailable")?;
        let output = BufReader::new(child.stdout.take().ok_or("PVS stdout unavailable")?);
        let mut s = Self {
            child,
            input: Some(input),
            output,
            sequence: 0,
        };
        let initialized = s.rpc(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"evidential-toolbus","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        if initialized["protocolVersion"] != "2025-06-18" {
            return Err("PVS MCP server did not negotiate protocol 2025-06-18".into());
        }
        s.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        Ok(s)
    }
    fn send(&mut self, request: &Value) -> Result<()> {
        let input = self.input.as_mut().ok_or("PVS transport closed")?;
        serde_json::to_writer(&mut *input, request)?;
        input.write_all(b"\n")?;
        input.flush()?;
        Ok(())
    }
    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return Err("PVS transport closed; command outcome is uncertain".into());
        }
        Ok(serde_json::from_str(&line)?)
    }
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        self.send(&json!({"jsonrpc":"2.0","id":self.sequence,"method":method,"params":params}))?;
        loop {
            let response = self.read()?;
            if response["id"].as_u64() != Some(self.sequence) {
                continue;
            }
            if let Some(e) = response.get("error") {
                return Err(format!("PVS MCP: {e}").into());
            }
            return Ok(response["result"].clone());
        }
    }
    pub fn call(&mut self, operation: &str, arguments: Value) -> Result<Value> {
        let output = self.rpc(
            "tools/call",
            json!({"name":format!("pvs_{operation}"),"arguments":arguments}),
        )?;
        if output["isError"] == true {
            return Err(format!("PVS: {}", output["content"]).into());
        }
        if let Some(result) = output.get("structuredContent") {
            return Ok(result.get("result").unwrap_or(result).clone());
        }
        // MCP untyped tool results are JSON in text blocks. Inventory is a row list.
        let rows = output["content"]
            .as_array()
            .ok_or("PVS response has no content")?;
        let values = rows
            .iter()
            .map(|row| {
                if row["type"] != "text" {
                    return Err("PVS response contains a non-text block".into());
                }
                let text = row["text"].as_str().ok_or("missing text in PVS response")?;
                Ok(serde_json::from_str::<Value>(text)?)
            })
            .collect::<Result<Vec<_>>>()?;
        if operation == "obligations" {
            return Ok(Value::Array(values));
        }
        let [value]: [Value; 1] = values
            .try_into()
            .map_err(|_| format!("PVS {operation} did not return one value"))?;
        Ok(value)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // Closing stdin lets the bridge shut down its native worker.
        self.input.take();
        let _ = self.child.wait();
    }
}

pub fn replay(
    config: &Configuration,
    work: &Path,
    source: &str,
    obligations: &[String],
) -> Result<Replay> {
    fs::create_dir_all(work)?;
    let work = work.canonicalize()?;
    let mut store = Store::open(work.join("operations.sqlite"))?;
    let execution = config.execution_id()?;
    let request = id(&("pvs-replay-v3", source, obligations, &execution))?;
    let operation = hex(&request);
    match store.begin(&operation,request)? {
        Operation::Complete(data)=>return Ok(serde_json::from_slice(&data)?),
        Operation::Uncertain=>return Err("previous proof attempt has an uncertain outcome; inspect its context or choose a new work directory".into()),
        Operation::Started=>{}
    }
    let context = work.join(&operation);
    fs::create_dir(&context)?;
    let path = context.join("etb_certificate.pvs");
    fs::write(&path, source)?;
    store.put(source.as_bytes())?;
    let mut session = Session::open(config, &context)?;
    let mut report = Replay {
        execution_id: execution,
        source_hash: hex(&digest(source.as_bytes())),
        verified: false,
        obligations: obligations.to_vec(),
        tccs: Vec::new(),
        transcript: Vec::new(),
        proof_file: None,
        proof_hash: None,
    };
    let log = context.join("transcript.jsonl");
    let mut stream = fs::File::create(log)?;
    let mut call = |name: &str, args: Value| -> Result<Value> {
        serde_json::to_writer(&mut stream, &json!({"operation":name,"request":args}))?;
        writeln!(stream)?;
        stream.sync_data()?;
        let result = session.call(name, args)?;
        serde_json::to_writer(&mut stream, &json!({"operation":name,"result":result}))?;
        writeln!(stream)?;
        stream.sync_data()?;
        report.transcript.push((name.to_owned(), result.clone()));
        Ok(result)
    };
    call("start", json!({"context":context,"file":"etb_certificate"}))?;
    let rows = call(
        "obligations",
        json!({"theory":format!("{}#etb_certificate",path.display())}),
    )?;
    let tccs: Vec<_> = rows
        .as_array()
        .ok_or("PVS obligation inventory is not a list")?
        .iter()
        .filter(|row| row["tcc"] == true)
        .map(|row| {
            row["name"]
                .as_str()
                .map(str::to_owned)
                .ok_or("unnamed PVS TCC")
        })
        .collect::<std::result::Result<_, _>>()?;
    let targets: Vec<_> = tccs.iter().chain(obligations).cloned().collect();
    for name in &targets {
        let formula = format!("{}#etb_certificate#{name}", path.display());
        let state = call("proof_open", json!({"formula":formula}))?;
        let sid = state["session_id"]
            .as_str()
            .ok_or("missing native proof session")?;
        let strategy = config.strategies.get(name).unwrap_or(&config.strategy);
        let mut result = call(
            "command",
            json!({"session_id":sid,"command":strategy,"wait":config.command_wait_seconds,"time_limit":config.command_limit_seconds,"expected_revision":state["revision"]}),
        )?;
        for _ in 0..config.max_polls {
            if result["running"] != true {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(config.poll_interval_ms));
            result = call("inspect", json!({"session_id":sid}))?;
        }
        if result["proof_result"] != "proved"
            || result["uncertain"] == true
            || result["running"] == true
        {
            let _ = call("close", json!({"session_id":sid}));
            report.tccs = tccs.clone();
            store.finish(&operation, request, &serde_json::to_vec(&report)?)?;
            return Ok(report);
        }
        let saved = call("save", json!({"formula":formula,"proof_id":sid}))?;
        if saved["status"] != "proved" {
            return Err(format!("PVS did not save a completed proof for {name}: {saved}").into());
        }
        call("close", json!({"session_id":sid}))?;
    }
    for name in &targets {
        let formula = format!("{}#etb_certificate#{name}", path.display());
        let checked = call(
            "verify",
            json!({"formula":formula,"scope":"declaration","timeout":config.replay_limit_seconds}),
        )?;
        if checked["isolated"] != true || checked["native"]["verified"] != true {
            report.tccs = tccs.clone();
            store.finish(&operation, request, &serde_json::to_vec(&report)?)?;
            return Ok(report);
        }
    }
    report.tccs = tccs;
    report.verified = true;
    let saved = context.join("etb_certificate.prf");
    report.proof_hash = Some(hex(&store.put(&fs::read(&saved)?)?));
    report.proof_file = Some(saved.display().to_string());
    store.finish(&operation, request, &serde_json::to_vec(&report)?)?;
    Ok(report)
}
