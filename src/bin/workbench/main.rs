mod inspector;
mod run;

use evidential_toolbus::workflow::{Algorithm, Event, Solver};
use gpui::{
    Application, Bounds, Context, Entity, FontWeight, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Root, Sizable, Theme,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    resizable::{h_resizable, resizable_panel},
    slider::{SliderEvent, SliderState},
    tab::{Tab, TabBar},
    v_flex,
};
use inspector::View;
use run::{Batch, Project};
use std::{collections::HashSet, fs, path::PathBuf, time::Duration};

#[derive(Default, PartialEq)]
enum Status {
    #[default]
    Ready,
    Running,
    Cancelling,
    Finished(&'static str),
    Failed,
}

#[derive(Default)]
struct Trace {
    dir: Option<PathBuf>,
    status: Status,
    events: Vec<Event>,
    diagnostics: String,
    output: gpui::SharedString,
    selected: Option<usize>,
    expanded: HashSet<(&'static str, usize)>,
    view: View,
}

struct Workbench {
    project: Project,
    model: Entity<InputState>,
    rules: Entity<InputState>,
    editing_rules: bool,
    slider: Entity<SliderState>,
    trace: Trace,
    error: Option<String>,
}

impl Workbench {
    fn new(
        project: Project,
        model: String,
        rules: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut editor = |text| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .code_editor("text")
                    .soft_wrap(false)
                    .default_value(text)
            })
        };
        let model = editor(model);
        let rules = editor(rules);
        let slider = cx.new(|_| SliderState::new());
        cx.subscribe(&slider, |this, _, SliderEvent::Change(value), cx| {
            this.trace.selected = Some(value.end() as usize);
            cx.notify();
        })
        .detach();

        Self {
            project,
            model,
            rules,
            editing_rules: false,
            slider,
            trace: Trace::default(),
            error: None,
        }
    }

    fn active(&self) -> bool {
        matches!(self.trace.status, Status::Running | Status::Cancelling)
    }

    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active() {
            return;
        }
        let mut job = match self
            .project
            .launch(&self.model.read(cx).value(), &self.rules.read(cx).value())
        {
            Ok(job) => job,
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        self.error = None;
        self.trace = Trace {
            dir: Some(job.dir.clone()),
            status: Status::Running,
            ..Default::default()
        };
        cx.notify();

        // Keep file I/O and deserialization off the UI thread. Only one batch can
        // be outstanding, and polling ends once the child and its log are done.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let (next, batch) = cx
                    .background_spawn(async move {
                        let batch = job.poll();
                        (job, batch)
                    })
                    .await;
                job = next;
                let more = batch.as_ref().is_ok_and(|b| b.more);
                let running = this.update_in(cx, |this, window, cx| {
                    match batch {
                        Ok(batch) => this.receive(batch, window, cx),
                        Err(err) => {
                            this.error = Some(err.to_string());
                            this.trace.status = Status::Failed;
                            cx.notify();
                        }
                    }
                    this.active()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
                if !more {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                }
            }
        })
        .detach();
    }

    fn receive(&mut self, batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        if batch.events.is_empty() && batch.diagnostics.is_empty() && batch.finished.is_none() {
            return;
        }
        let trace = &mut self.trace;
        trace.diagnostics.push_str(&batch.diagnostics);
        if !batch.events.is_empty() {
            if trace.events.is_empty() {
                // The slider measures its track during its first paint.
                cx.on_next_frame(window, |_, _, cx| cx.notify());
            }
            trace.events.extend(batch.events);
            self.sync_slider(cx);
        }
        if let Some(done) = batch.finished {
            self.trace.output = done.output.into();
            if done.status.success() {
                self.trace.status = Status::Finished(done.summary);
            } else {
                self.trace.status = Status::Failed;
                self.error = Some(format!("Verification failed ({})", done.status));
                self.trace.view = View::Result;
            }
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(dir) = &self.trace.dir
            && self.trace.status == Status::Running
        {
            match fs::write(dir.join("cancel"), []) {
                Ok(()) => self.trace.status = Status::Cancelling,
                Err(err) => self.error = Some(err.to_string()),
            }
            cx.notify();
        }
    }

    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let action = if self.active() {
            Button::new("cancel")
                .danger()
                .icon(IconName::Close)
                .label("Cancel search")
                .disabled(self.trace.status == Status::Cancelling)
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            Button::new("run")
                .primary()
                .icon(IconName::ArrowRight)
                .label("Run verification")
                .on_click(cx.listener(|this, _, window, cx| this.launch(window, cx)))
        };
        h_flex()
            .flex_none()
            .h(px(60.))
            .px_5()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size_8()
                    .rounded_lg()
                    .bg(theme.primary)
                    .text_color(theme.primary_foreground)
                    .child(Icon::new(IconName::GalleryVerticalEnd).size_5()),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(17.))
                    .child("Evidential Toolbus"),
            )
            .child(div().h_5().w_px().bg(theme.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(self.project.model_name.clone()),
            )
            .child(action)
    }

    fn source(&self, cx: &Context<Self>) -> impl IntoElement {
        let state = if self.editing_rules {
            &self.rules
        } else {
            &self.model
        };
        v_flex()
            .size_full()
            .child(
                TabBar::new("source")
                    .underline()
                    .px_3()
                    .child(
                        Tab::new()
                            .prefix(Icon::new(IconName::File).mr_1p5())
                            .label("SAL SXML"),
                    )
                    .child(
                        Tab::new()
                            .prefix(Icon::new(IconName::SquareTerminal).mr_1p5())
                            .label("Datalog rules"),
                    )
                    .selected_index(self.editing_rules as usize)
                    .on_click(cx.listener(|this, index, window, cx| {
                        this.editing_rules = *index == 1;
                        let state = if this.editing_rules {
                            &this.rules
                        } else {
                            &this.model
                        };
                        state.update(cx, |state, cx| state.focus(window, cx));
                        cx.notify();
                    })),
            )
            .child(
                div().flex_1().min_h_0().overflow_hidden().pt_2().child(
                    Input::new(state)
                        .h_full()
                        .appearance(false)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(13.)),
                ),
            )
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let settings = &self.project.profile.settings;
        let algorithm = match settings.algorithm {
            Algorithm::Pdr => "PDR",
            Algorithm::KInduction => "k-induction",
        };
        let solver = match settings.solver {
            Solver::Dpll => "DPLL",
            Solver::Mcsat => "MCSAT",
        };
        let (status, color) = match self.trace.status {
            Status::Ready => ("Ready", theme.muted_foreground),
            Status::Running => ("Running", theme.primary),
            Status::Cancelling => ("Cancelling", theme.warning),
            Status::Finished(label) => (label, theme.primary),
            Status::Failed => ("Run failed", theme.danger),
        };
        h_flex()
            .flex_none()
            .h_9()
            .px_4()
            .gap_2()
            .text_xs()
            .bg(theme.muted)
            .border_t_1()
            .border_color(theme.border)
            .child(div().size_2().rounded_full().bg(color))
            .child(status)
            .when_some(self.error.clone(), |row, err| {
                row.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.danger)
                        .child(err),
                )
            })
            .child(div().flex_1())
            .child(format!("Search   {algorithm}     ·     Yices   {solver}"))
            .when(self.project.pvs_config.is_some(), |row| {
                row.child("  ·     PVS replay")
            })
            .when_some(self.trace.dir.clone(), |row, dir| {
                row.child(
                    Button::new("open-run")
                        .ghost()
                        .xsmall()
                        .icon(IconName::FolderOpen)
                        .label("Run folder")
                        .tooltip(dir.display().to_string())
                        .on_click(move |_, _, cx| cx.open_with_system(&dir)),
                )
            })
    }
}

impl Render for Workbench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(self.toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("split")
                        .child(
                            resizable_panel()
                                .size(px(475.))
                                .size_range(px(315.)..gpui::Pixels::MAX)
                                .child(self.source(cx)),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(480.)..gpui::Pixels::MAX)
                                .child(self.inspector(cx)),
                        ),
                ),
            )
            .child(self.footer(cx))
    }
}

gpui::actions!(workbench, [Quit]);

fn main() {
    let (project, model, rules) = Project::open().unwrap_or_else(|err| {
        eprintln!("etb-workbench: {err}");
        std::process::exit(1);
    });
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            let theme = Theme::global_mut(cx);
            theme.primary = rgb(0x08786f).into();
            theme.primary_hover = rgb(0x09665f).into();
            theme.primary_active = rgb(0x08534e).into();
            theme.primary_foreground = rgb(0xffffff).into();
            if theme.is_dark() {
                theme.background = rgb(0x14181e).into();
                theme.foreground = rgb(0xe2e8f0).into();
                theme.muted = rgb(0x202730).into();
                theme.muted_foreground = rgb(0xa2afbf).into();
                theme.border = rgb(0x313c48).into();
                theme.danger = rgb(0xff938d).into();
                theme.danger_hover = rgb(0xffaba6).into();
                theme.danger_active = rgb(0xfa807a).into();
                theme.danger_foreground = rgb(0x371515).into();
                theme.primary = rgb(0x5ad5be).into();
                theme.primary_hover = rgb(0x77e3cd).into();
                theme.primary_active = rgb(0x42bda5).into();
                theme.primary_foreground = rgb(0x0c2925).into();
            }
            theme.slider_bar = theme.primary;
            theme.slider_thumb = theme.background;
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.bind_keys([
                gpui::KeyBinding::new("cmd-q", Quit, None),
                gpui::KeyBinding::new("cmd-w", Quit, None),
            ]);
            cx.on_window_closed(|cx| cx.quit()).detach();
            let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(850.), px(580.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Evidential Toolbus".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| Workbench::new(project, model, rules, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            })
            .expect("open workbench window");
            cx.activate(true);
        });
}
