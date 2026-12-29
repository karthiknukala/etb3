use eframe::egui;
use evidential_toolbus::{
    Result,
    workflow::{Event, Profile},
};
use std::{
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(PartialEq)]
enum Editor {
    Model,
    Rules,
}
#[derive(PartialEq)]
enum View {
    Frames,
    Evidence,
    Result,
}

struct Workbench {
    model: String,
    rules: String,
    profile: Profile,
    executable: PathBuf,
    pvs_config: Option<PathBuf>,
    run_root: PathBuf,
    run: Option<PathBuf>,
    child: Option<Child>,
    offset: u64,
    events: Vec<Event>,
    diagnostics: String,
    output: String,
    selected: Option<usize>,
    editor: Editor,
    view: View,
    error: Option<String>,
}

impl Workbench {
    fn open() -> Result<Self> {
        let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        let [root, executable, profile, model, pvs @ ..] = args.as_slice() else {
            return Err(
                "usage: etb-workbench RUN_DIRECTORY ETB PROFILE MODEL.sxml [PVS_CONFIG]".into(),
            );
        };
        if pvs.len() > 1 {
            return Err("expected at most one PVS configuration".into());
        }
        fs::create_dir_all(root)?;
        let run_root = root.canonicalize()?;
        let profile = Profile::read(profile)?;
        let model = fs::read_to_string(model)?;
        evidential_toolbus::sal::import(&model)?;
        Ok(Self {
            model,
            rules: fs::read_to_string(&profile.rules)?,
            profile,
            executable: executable.canonicalize()?,
            pvs_config: pvs.first().map(|p| p.canonicalize()).transpose()?,
            run_root,
            run: None,
            child: None,
            offset: 0,
            events: Vec::new(),
            diagnostics: String::new(),
            output: String::new(),
            selected: None,
            editor: Editor::Model,
            view: View::Frames,
            error: None,
        })
    }

    fn launch(&mut self) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let run = self.run_root.join(format!("{now}-{}", std::process::id()));
        fs::create_dir_all(&run)?;
        let run = run.canonicalize()?;
        let sxml = run.join("model.sxml");
        let config = run.join("search.json");
        let mut profile = self.profile.clone();
        profile.rules = run.join("workflow.dl");
        fs::write(&sxml, &self.model)?;
        fs::write(&profile.rules, &self.rules)?;
        fs::write(&config, serde_json::to_vec_pretty(&profile)?)?;
        let mut job = Command::new(&self.executable);
        job.arg("verify")
            .arg(config)
            .arg(sxml)
            .arg("--events")
            .arg("--cancel-file")
            .arg(run.join("cancel"))
            .stdin(Stdio::null())
            .stdout(fs::File::create(run.join("result.json"))?)
            .stderr(fs::File::create(run.join("events.jsonl"))?);
        if let Some(config) = &self.pvs_config {
            job.arg("--pvs").arg(config).arg(run.join("pvs"));
        }
        self.child = Some(job.spawn()?);
        self.run = Some(run);
        self.offset = 0;
        self.events.clear();
        self.diagnostics.clear();
        self.output.clear();
        self.selected = None;
        self.view = View::Frames;
        Ok(())
    }
    fn poll(&mut self) -> Result<()> {
        if let Some(child) = &mut self.child
            && child.try_wait()?.is_some()
        {
            self.child = None;
        }
        let Some(run) = &self.run else {
            return Ok(());
        };
        if let Ok(file) = fs::File::open(run.join("events.jsonl")) {
            let mut reader = BufReader::new(file);
            reader.seek(SeekFrom::Start(self.offset))?;
            for _ in 0..256 {
                let mut line = String::new();
                let size = reader.read_line(&mut line)?;
                if size == 0 || !line.ends_with('\n') {
                    break;
                }
                self.offset += size as u64;
                match serde_json::from_str(&line) {
                    Ok(event) => self.events.push(event),
                    Err(_) => self.diagnostics.push_str(&line),
                }
            }
        }
        let result = fs::read_to_string(run.join("result.json")).unwrap_or_default();
        if !result.is_empty() {
            self.output = result;
        }
        Ok(())
    }
    fn stop(&self) -> Result<()> {
        let run = self.run.as_ref().ok_or("No run to cancel")?;
        fs::write(run.join("cancel"), [])?;
        Ok(())
    }
}

impl eframe::App for Workbench {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Err(e) = self.poll() {
            self.error = Some(e.to_string());
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Evidential Toolbus");
                ui.separator();
                if ui
                    .add_enabled(self.child.is_none(), egui::Button::new("Run verification"))
                    .clicked()
                {
                    self.error = self.launch().err().map(|e| e.to_string());
                }
                if ui
                    .add_enabled(self.child.is_some(), egui::Button::new("Cancel search"))
                    .clicked()
                {
                    self.error = self.stop().err().map(|e| e.to_string());
                }
                if self.child.is_some() {
                    ui.spinner();
                }
                if let Some(e) = &self.error {
                    ui.colored_label(egui::Color32::LIGHT_RED, e);
                }
            });
            ui.add_space(6.0);
        });
        egui::SidePanel::left("program")
            .default_width(430.0)
            .min_width(330.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(format!(
                    "Search algorithm  {:?}",
                    self.profile.settings.algorithm
                ));
                ui.separator();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.editor, Editor::Model, "SAL SXML");
                    ui.selectable_value(&mut self.editor, Editor::Rules, "Datalog rules");
                });
                egui::ScrollArea::both().show(ui, |ui| {
                    let text = if self.editor == Editor::Model {
                        &mut self.model
                    } else {
                        &mut self.rules
                    };
                    ui.add(
                        egui::TextEdit::multiline(text)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(24),
                    );
                });
            });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.view, View::Frames, "Frames and obligations");
                ui.selectable_value(&mut self.view, View::Evidence, "Derivation");
                ui.selectable_value(&mut self.view, View::Result, "Result and replay");
            });
            ui.separator();
            if self.events.is_empty() && self.output.is_empty() && self.diagnostics.is_empty() {
                ui.label("Run a model to inspect its search and evidence.");
                return;
            }
            if let Some(last) = self.events.len().checked_sub(1) {
                let mut index = self.selected.unwrap_or(last).min(last);
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Slider::new(&mut index, 0..=last).text("Step"))
                        .changed()
                    {
                        self.selected = Some(index);
                    }
                    if ui.button("Follow latest").clicked() {
                        self.selected = None;
                    }
                });
                let event = &self.events[index];
                ui.label(format!("{} · {}", event.phase, event.decision));
                egui::ScrollArea::vertical()
                    .id_salt("details")
                    .show(ui, |ui| match self.view {
                        View::Frames => {
                            for (index, clauses) in event.frames.iter().enumerate() {
                                ui.collapsing(
                                    format!("Frame {index} · {} clauses", clauses.len()),
                                    |ui| {
                                        for clause in clauses {
                                            ui.monospace(clause.to_string());
                                        }
                                    },
                                );
                            }
                            ui.separator();
                            for (level, expr) in &event.obligations {
                                ui.monospace(format!("F[{level}]  {expr}"));
                            }
                        }
                        View::Evidence => {
                            ui.monospace(&event.snapshot_id);
                            for (id, formula) in &event.queries {
                                ui.collapsing(
                                    format!(
                                        "SMT query {}",
                                        id.chars().take(12).collect::<String>()
                                    ),
                                    |ui| {
                                        ui.monospace(formula.to_string());
                                    },
                                );
                            }
                            for (id, answer) in &event.solver_answers {
                                ui.collapsing(
                                    format!(
                                        "{:?} · {}",
                                        answer.outcome,
                                        id.chars().take(12).collect::<String>()
                                    ),
                                    |ui| {
                                        if let Some(model) = &answer.native_model {
                                            ui.monospace(model);
                                        }
                                    },
                                );
                            }
                            for (fact, source) in &event.derivations {
                                ui.collapsing(
                                    format!("{}({})", fact.predicate, fact.row.join(", ")),
                                    |ui| {
                                        ui.monospace(format!("{source:#?}"));
                                    },
                                );
                            }
                        }
                        View::Result => self.result(ui),
                    });
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| self.result(ui));
            }
        });
    }
}

impl Workbench {
    fn result(&self, ui: &mut egui::Ui) {
        if !self.output.is_empty() {
            ui.monospace(&self.output);
        }
        if !self.diagnostics.is_empty() {
            ui.monospace(&self.diagnostics);
        }
        if let Some(path) = &self.run {
            ui.label(path.display().to_string());
        }
    }
}

fn main() -> eframe::Result {
    let app = match Workbench::open() {
        Ok(app) => app,
        Err(error) => {
            eprintln!("etb-workbench: {error}");
            std::process::exit(1);
        }
    };
    eframe::run_native(
        "Evidential Toolbus",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1180.0, 760.0])
                .with_min_inner_size([850.0, 580.0]),
            ..Default::default()
        },
        Box::new(|_ctx| Ok(Box::new(app))),
    )
}
