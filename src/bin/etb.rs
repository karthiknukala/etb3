use evidential_toolbus::{
    Result,
    datalog::{Database, Program},
    providers::pvs,
    sal,
    workflow::{self, Conclusion, Profile},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const USAGE: &str = "etb verify PROFILE MODEL.sxml [--pvs CONFIG WORKSPACE] [--events] [--cancel-file PATH]
 etb describe-search PROFILE
 etb identify-sal SAL_CONFIG
 etb identify-pvs PVS_CONFIG
 etb sal-export SAL_CONFIG SOURCE.sal THEOREM OUTPUT.sxml
 etb emit-pvs UNIT [OUTPUT.pvs]
 etb elaborate-pvs UNIT PVS_CONFIG WORKSPACE
 etb principal SIGNING_KEY
 etb datalog PROGRAM RELATION MAX_STEPS
 etb probability PROGRAM RELATION MAX_STEPS MAX_WORLDS
 etb check-probability EVIDENCE SIGNER_HEX MAX_STEPS MAX_WORLDS
 etb prove QUERY OUTPUT MAX_STEPS MAX_DEPTH
 etb check-proof QUERY PROOF
 etb serve NODE_CONFIG
 etb query NODE_CONFIG PEER RELATION [PREFIX...]
 etb federated-sal-verify NODE_CONFIG PEER ENTRY SOURCE.sal THEOREM PROFILE [--certificate OUTPUT TRUST] [--sxml OUTPUT.sxml]
 etb check-sal-workflow CERTIFICATE TRUST SOURCE.sal THEOREM PROFILE";

fn next(args: &mut impl Iterator<Item = String>, name: &str) -> Result<String> {
    args.next().ok_or_else(|| format!("missing {name}").into())
}

fn context(path: &Path) -> Result<&str> {
    path.file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "SAL source requires a context filename".into())
}

fn verify(args: &mut impl Iterator<Item = String>) -> Result<()> {
    let profile = Profile::read(Path::new(&next(args, "search profile")?))?;
    let contract = profile.contract()?;
    let model = sal::import(&fs::read_to_string(next(args, "SXML model")?)?)?.model;
    let mut proof = None;
    let mut events = false;
    let mut cancel_file = None;
    while let Some(option) = args.next() {
        match option.as_str() {
            "--pvs" => {
                let cfg = pvs::Configuration::read(Path::new(&next(args, "PVS configuration")?))?;
                proof = Some((cfg, PathBuf::from(next(args, "PVS workspace")?)));
            }
            "--events" => events = true,
            "--cancel-file" => cancel_file = Some(PathBuf::from(next(args, "cancel file")?)),
            _ => return Err(format!("unknown verification option {option}").into()),
        }
    }
    let cancelled = AtomicBool::new(false);
    let report = std::thread::scope(|scope| {
        let (finish, monitor) = std::sync::mpsc::channel::<()>();
        let flag = &cancelled;
        if let Some(path) = cancel_file {
            scope.spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    monitor.recv_timeout(std::time::Duration::from_millis(100))
                {
                    if path.exists() {
                        flag.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            });
        }
        let report = workflow::run(
            &model,
            &profile.yices_library,
            &contract,
            &cancelled,
            |event| {
                if events {
                    eprintln!(
                        "{}",
                        serde_json::to_string(&event).expect("serializable event")
                    );
                }
            },
        );
        let _ = finish.send(());
        report
    })?;
    let mut replay = None;
    if let Some((config, work)) = proof
        && matches!(report.conclusion, Conclusion::Candidate { .. })
    {
        let (source, obligations) = workflow::reconstruct(&model, &report.conclusion)?
            .ok_or("candidate has no proof obligations")?;
        replay = Some(pvs::replay(&config, &work, &source, &obligations)?);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({"search": report, "pvs_replay": replay}))?
    );
    Ok(())
}

#[cfg(feature = "federation")]
fn federated_verify(args: &mut impl Iterator<Item = String>) -> Result<()> {
    use evidential_toolbus::{
        evidence::encode,
        federation::{
            Configuration,
            certificate::{Certificate, Input, Trust},
            cli_query,
        },
    };
    let config = Configuration::read(Path::new(&next(args, "node configuration")?))?;
    let peer = next(args, "coordinator peer")?;
    let entry = next(args, "entry relation")?;
    let file = PathBuf::from(next(args, "SAL source file")?);
    let source = fs::read_to_string(&file)?;
    let theorem = next(args, "SAL theorem")?;
    let profile = next(args, "search profile name")?;
    let input = Input {
        context: context(&file)?,
        theorem: &theorem,
        source: &source,
    };
    let mut sxml = None;
    let mut export = None;
    while let Some(option) = args.next() {
        match option.as_str() {
            "--certificate" => {
                let path = next(args, "certificate output")?;
                let trust: Trust = serde_json::from_slice(&fs::read(next(
                    args,
                    "workflow trust configuration",
                )?)?)?;
                if trust.entry != entry {
                    return Err("requested entry relation differs from the pinned workflow".into());
                }
                export = Some((path, trust));
            }
            "--sxml" => sxml = Some(next(args, "SXML output")?),
            _ => return Err(format!("unknown federated verification option {option}").into()),
        }
    }
    if sxml.is_some() && export.is_none() {
        return Err("--sxml requires --certificate".into());
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let events = runtime.block_on(cli_query(&config, &peer, entry, input.prefix(&profile)))?;
    if let Some((output, trust)) = export {
        let certificate = Certificate::build(events, &trust, input, &profile)?;
        let verified = certificate.check(&trust, input, &profile)?;
        if let Some(path) = sxml {
            fs::write(path, &verified.sal.sxml)?;
        }
        fs::write(output, encode(&certificate)?)?;
        println!("{}", serde_json::to_string_pretty(&verified)?);
    } else {
        for event in events {
            println!("{}", serde_json::to_string(&event)?);
        }
    }
    Ok(())
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--help" | "help") => println!("{USAGE}"),
        Some("verify") => verify(&mut args)?,
        Some("describe-search") => {
            let profile = Profile::read(Path::new(&next(&mut args, "search profile")?))?;
            println!("{}", serde_json::to_string_pretty(&profile.contract()?)?);
        }
        Some("identify-sal") => {
            let config =
                sal::Configuration::read(Path::new(&next(&mut args, "SAL configuration")?))?;
            println!("{}", config.execution_id()?);
        }
        Some("identify-pvs") => {
            let config =
                pvs::Configuration::read(Path::new(&next(&mut args, "PVS configuration")?))?;
            println!("{}", config.execution_id()?);
        }
        Some("sal-export") => {
            let config =
                sal::Configuration::read(Path::new(&next(&mut args, "SAL configuration")?))?;
            let path = PathBuf::from(next(&mut args, "SAL source file")?);
            let theorem = next(&mut args, "SAL theorem")?;
            let output = next(&mut args, "SXML output")?;
            let report = sal::export(
                &config,
                context(&path)?,
                &theorem,
                &fs::read_to_string(&path)?,
            )?;
            fs::write(output, report.sxml)?;
        }
        Some("emit-pvs") => {
            let unit: evidential_toolbus::rich::Unit =
                serde_json::from_slice(&fs::read(next(&mut args, "structured PVS unit")?)?)?;
            let source = unit.pvs()?;
            if let Some(path) = args.next() {
                fs::write(path, source)?;
            } else {
                print!("{source}");
            }
        }
        Some("elaborate-pvs") => {
            let unit: evidential_toolbus::rich::Unit =
                serde_json::from_slice(&fs::read(next(&mut args, "structured PVS unit")?)?)?;
            let cfg = pvs::Configuration::read(Path::new(&next(&mut args, "PVS configuration")?))?;
            let workspace = PathBuf::from(next(&mut args, "PVS workspace")?);
            fs::create_dir_all(&workspace)?;
            let workspace = workspace.canonicalize()?;
            let path = workspace.join(format!("{}.pvs", unit.name()?));
            let source = unit.pvs()?;
            match fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                Ok(mut file) => std::io::Write::write_all(&mut file, source.as_bytes())?,
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        && fs::read_to_string(&path)? == source => {}
                Err(e) => return Err(e.into()),
            }
            let mut session = pvs::Session::open(&cfg, &workspace)?;
            let started = session.call(
                "start",
                serde_json::json!({"context":workspace,"file":unit.name()?}),
            )?;
            let theory = format!("{}#{}", path.display(), unit.name()?);
            let obligations = session.call("obligations", serde_json::json!({"theory":theory}))?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"pvs":started,"obligations":obligations})
                )?
            );
        }
        Some("principal") => {
            let bytes = fs::read(next(&mut args, "raw 32-byte signing key")?)?;
            let seed: [u8; 32] = bytes
                .try_into()
                .map_err(|_| "expected exactly 32 signing key bytes")?;
            let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
            println!("{}", evidential_toolbus::evidence::hex(public.as_bytes()));
        }
        Some("prove") => {
            let query = serde_json::from_slice(&fs::read(next(&mut args, "Cyberlogic query")?)?)?;
            let output = next(&mut args, "proof output")?;
            let steps = next(&mut args, "proof steps")?.parse()?;
            let depth = next(&mut args, "proof depth")?.parse()?;
            if let Some(proof) = evidential_toolbus::cyberlogic::search(&query, steps, depth)? {
                fs::write(output, evidential_toolbus::evidence::encode(&proof)?)?;
                println!("proved");
            } else {
                println!("incomplete");
            }
        }
        Some("check-proof") => {
            let query: evidential_toolbus::cyberlogic::Query =
                serde_json::from_slice(&fs::read(next(&mut args, "Cyberlogic query")?)?)?;
            let proof: evidential_toolbus::cyberlogic::Proof =
                ciborium::from_reader(fs::read(next(&mut args, "proof file")?)?.as_slice())?;
            proof.bundle.check(proof.root, &query.goal, &query.policy)?;
            println!("verified");
        }
        #[cfg(feature = "federation")]
        Some("check-probability") => {
            use evidential_toolbus::federation::certificate::ToolEvidence;
            let evidence: ToolEvidence =
                serde_json::from_slice(&fs::read(next(&mut args, "probability evidence")?)?)?;
            let hex = next(&mut args, "trusted signer public key as hex")?;
            if hex.len() != 64 {
                return Err("expected 64 hex characters for the signer public key".into());
            }
            let key = hex
                .as_bytes()
                .chunks_exact(2)
                .map(|bytes| Ok(u8::from_str_radix(std::str::from_utf8(bytes)?, 16)?))
                .collect::<Result<Vec<_>>>()?;
            let steps = next(&mut args, "replay step limit")?.parse()?;
            let worlds = next(&mut args, "replay world limit")?.parse()?;
            evidence.check_probability(
                key.try_into().map_err(|_| "expected 32 public-key bytes")?,
                steps,
                worlds,
            )?;
            println!("verified");
        }
        Some("probability") => {
            let program = Program::parse(&fs::read_to_string(next(
                &mut args,
                "probabilistic program",
            )?)?)?;
            let relation = next(&mut args, "answer relation")?;
            let steps = next(&mut args, "inference steps")?.parse()?;
            let worlds = next(&mut args, "maximum worlds")?.parse()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&program.probabilities(&relation, steps, worlds)?)?
            );
        }
        Some("datalog") => {
            let program = Program::parse(&fs::read_to_string(next(&mut args, "program")?)?)?;
            let predicate = next(&mut args, "answer relation")?;
            let limit = next(&mut args, "Datalog steps")?.parse()?;
            let mut db = Database::default();
            let status = program.run(&mut db, &mut (), limit)?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"completion":status,"answers":db.rows(&predicate).collect::<Vec<_>>()})
                )?
            );
        }
        #[cfg(feature = "federation")]
        Some("federated-sal-verify") => federated_verify(&mut args)?,
        #[cfg(feature = "federation")]
        Some("check-sal-workflow") => {
            use evidential_toolbus::federation::certificate::{Certificate, Input, Trust};
            let certificate =
                Certificate::read(&fs::read(next(&mut args, "workflow certificate")?)?)?;
            let trust: Trust = serde_json::from_slice(&fs::read(next(
                &mut args,
                "workflow trust configuration",
            )?)?)?;
            let file = PathBuf::from(next(&mut args, "expected SAL source file")?);
            let source = fs::read_to_string(&file)?;
            let theorem = next(&mut args, "SAL theorem")?;
            let profile = next(&mut args, "search profile name")?;
            let input = Input {
                context: context(&file)?,
                theorem: &theorem,
                source: &source,
            };
            let verified = certificate.check(&trust, input, &profile)?;
            println!("{}", serde_json::to_string_pretty(&verified)?);
        }
        #[cfg(feature = "federation")]
        Some("query") => {
            let config = evidential_toolbus::federation::Configuration::read(Path::new(&next(
                &mut args,
                "node configuration",
            )?))?;
            let peer = next(&mut args, "peer")?;
            let predicate = next(&mut args, "answer relation")?;
            let runtime = tokio::runtime::Runtime::new()?;
            let events = runtime.block_on(evidential_toolbus::federation::cli_query(
                &config,
                &peer,
                predicate,
                args.by_ref().collect(),
            ))?;
            for event in events {
                println!("{}", serde_json::to_string(&event)?);
            }
        }
        #[cfg(feature = "federation")]
        Some("serve") => {
            let config = next(&mut args, "node configuration")?;
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(evidential_toolbus::federation::serve(Path::new(&config)))?;
        }
        Some(command) => return Err(format!("unknown command {command}; see etb --help").into()),
    }
    if let Some(arg) = args.next() {
        return Err(format!("unexpected argument {arg}").into());
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("etb: {error}");
        std::process::exit(1);
    }
}
