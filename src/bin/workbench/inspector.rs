use super::Workbench;
use evidential_toolbus::workflow::Event;
use gpui::{App, Context, Div, FontWeight, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    scroll::ScrollableElement,
    slider::{Slider, SliderState},
    spinner::Spinner,
    tab::TabBar,
    v_flex,
};

#[derive(Clone, Copy, Default, PartialEq)]
pub enum View {
    #[default]
    Frames,
    Evidence,
    Result,
}

impl Workbench {
    fn index(&self) -> Option<usize> {
        let last = self.trace.events.len().checked_sub(1)?;
        Some(self.trace.selected.unwrap_or(last).min(last))
    }

    pub fn sync_slider(&self, cx: &mut Context<Self>) {
        if let Some(index) = self.index() {
            let last = self.trace.events.len() - 1;
            self.slider.update(cx, |slider, cx| {
                // Updating the range must preserve the track bounds used for hit testing.
                *slider = std::mem::replace(slider, SliderState::new())
                    .max(last as f32)
                    .default_value(index as f32);
                cx.notify();
            });
        }
    }

    fn seek(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.trace.selected = index;
        self.sync_slider(cx);
        cx.notify();
    }

    fn timeline(&self, index: usize, cx: &Context<Self>) -> Div {
        let event = &self.trace.events[index];
        let last = self.trace.events.len() - 1;
        let following = self.trace.selected.is_none();
        v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(format!(
                        "Step {} / {}",
                        event.step, self.trace.events[last].step
                    )))
                    .child(
                        Button::new("prev")
                            .ghost()
                            .small()
                            .icon(IconName::ChevronLeft)
                            .tooltip("Previous step")
                            .disabled(index == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.seek(Some(index.saturating_sub(1)), cx)
                            })),
                    )
                    .child(Slider::new(&self.slider).mx_2().disabled(last == 0))
                    .child(
                        Button::new("next")
                            .ghost()
                            .small()
                            .icon(IconName::ChevronRight)
                            .tooltip("Next step")
                            .disabled(index == last)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.seek(Some(index + 1), cx)),
                            ),
                    )
                    .child(
                        Button::new("follow")
                            .small()
                            .label(if following {
                                "Following latest"
                            } else {
                                "Follow latest"
                            })
                            .w(px(124.))
                            .when(following, |b| b.ghost().text_color(cx.theme().primary))
                            .on_click(cx.listener(|this, _, _, cx| this.seek(None, cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .text_size(px(13.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(
                        div()
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .bg(cx.theme().muted)
                            .child(event.phase.clone()),
                    )
                    .child(event.decision.clone()),
            )
    }

    pub fn inspector(&self, cx: &Context<Self>) -> Div {
        let trace = &self.trace;
        let tabs = TabBar::new("views")
            .underline()
            .px_4()
            .child("Frames & obligations")
            .child("Derivation")
            .child("Result & replay")
            .selected_index(trace.view as usize)
            .on_click(cx.listener(|this, index, _, cx| {
                this.trace.view = [View::Frames, View::Evidence, View::Result][*index];
                cx.notify();
            }));
        let panel = v_flex().size_full().child(tabs);
        if trace.dir.is_none()
            || (trace.events.is_empty() && self.active() && trace.diagnostics.is_empty())
        {
            let (heading, hint) = if self.active() {
                (
                    "Running verification",
                    "Waiting for the first search event.",
                )
            } else {
                match trace.view {
                    View::Frames => (
                        "No search steps yet",
                        "Run verification to inspect frames and obligations.",
                    ),
                    View::Evidence => (
                        "No derivation yet",
                        "Run verification to inspect solver queries and Datalog facts.",
                    ),
                    View::Result => (
                        "No result yet",
                        "Run verification to see the report and replay details.",
                    ),
                }
            };
            return panel.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size_12()
                            .mb_2()
                            .rounded_xl()
                            .bg(cx.theme().primary.opacity(0.1))
                            .text_color(cx.theme().primary)
                            .when(self.active(), |d| d.child(Spinner::new()))
                            .when(!self.active(), |d| {
                                d.child(Icon::new(IconName::GalleryVerticalEnd).size_6())
                            }),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_base()
                            .child(heading),
                    )
                    .child(div().text_color(cx.theme().muted_foreground).child(hint)),
            );
        }
        let (panel, body) = if let Some(index) = self.index() {
            let event = &trace.events[index];
            let body = match trace.view {
                View::Frames => self.frames(event, cx),
                View::Evidence => self.evidence(event, cx),
                View::Result => self.result(cx),
            };
            (panel.child(self.timeline(index, cx)), body)
        } else {
            (panel, self.result(cx))
        };
        panel.child(
            div()
                .id(("details", trace.view as usize))
                .flex_1()
                .min_h_0()
                .child(div().overflow_y_scrollbar().child(body.p_4())),
        )
    }

    fn disclosure(
        &self,
        key: (&'static str, usize),
        title: String,
        content: impl FnOnce() -> String,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let open = self.trace.expanded.contains(&key);
        let icon = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        v_flex()
            .id(key)
            .flex_none()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("title")
                    .px_3()
                    .py_2()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().muted))
                    .child(
                        Icon::new(icon)
                            .small()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.trace.expanded.remove(&key) {
                            this.trace.expanded.insert(key);
                        }
                        cx.notify();
                    })),
            )
            .when(open, |row| row.child(code(content(), cx).mx_3().mb_3()))
    }

    fn frames(&self, event: &Event, cx: &Context<Self>) -> Div {
        v_flex()
            .gap_2()
            .child(heading(format!("Frames  ·  {}", event.frames.len())))
            .children(event.frames.iter().enumerate().map(|(i, clauses)| {
                let count = match clauses.len() {
                    1 => "1 clause".to_string(),
                    n => format!("{n} clauses"),
                };
                self.disclosure(
                    ("frame", i),
                    format!("Frame {i}   ·   {count}"),
                    || {
                        if clauses.is_empty() {
                            return "TRUE".into();
                        }
                        clauses
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n")
                    },
                    cx,
                )
            }))
            .child(heading(format!("Obligations  ·  {}", event.obligations.len())).mt_3())
            .when(event.obligations.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("No pending obligations at this step."),
                )
            })
            .children(
                event
                    .obligations
                    .iter()
                    .enumerate()
                    .map(|(i, (level, expr))| {
                        div()
                            .id(("obligation", i))
                            .child(code(format!("F[{level}]  {expr}"), cx))
                    }),
            )
    }

    fn evidence(&self, event: &Event, cx: &Context<Self>) -> Div {
        v_flex()
            .gap_2()
            .child(heading("Snapshot"))
            .child(
                div()
                    .id("snapshot")
                    .child(code(event.snapshot_id.clone(), cx)),
            )
            .child(heading(format!("SMT queries  ·  {}", event.queries.len())).mt_3())
            .children(event.queries.iter().enumerate().map(|(i, (id, expr))| {
                self.disclosure(
                    ("query", i),
                    format!("SMT query   {}", short(id)),
                    || format!("{id}\n\n{expr}"),
                    cx,
                )
            }))
            .child(heading(format!("Solver answers  ·  {}", event.solver_answers.len())).mt_3())
            .children(
                event
                    .solver_answers
                    .iter()
                    .enumerate()
                    .map(|(i, (id, answer))| {
                        self.disclosure(
                            ("answer", i),
                            format!("{:?}   ·   {}", answer.outcome, short(id)),
                            || {
                                format!(
                                    "{id}\n\n{}",
                                    answer
                                        .native_model
                                        .clone()
                                        .unwrap_or_else(|| format!("{:?}", answer.outcome))
                                )
                            },
                            cx,
                        )
                    }),
            )
            .child(heading(format!("Datalog facts  ·  {}", event.derivations.len())).mt_3())
            .children(
                event
                    .derivations
                    .iter()
                    .enumerate()
                    .map(|(i, (fact, source))| {
                        let title = format!("{}({})", fact.predicate, fact.row.join(", "));
                        self.disclosure(
                            ("fact", i),
                            title.clone(),
                            || format!("{title}\n\n{source:#?}"),
                            cx,
                        )
                    }),
            )
    }

    fn result(&self, cx: &App) -> Div {
        let trace = &self.trace;
        v_flex()
            .gap_3()
            .when_some(trace.dir.as_ref(), |d, dir| {
                d.child(heading("Run directory"))
                    .child(div().id("path").child(code(dir.display().to_string(), cx)))
            })
            .when(!trace.diagnostics.is_empty(), |d| {
                d.child(heading("Diagnostics").text_color(cx.theme().danger))
                    .child(
                        div()
                            .id("diagnostics")
                            .child(code(trace.diagnostics.clone(), cx)),
                    )
            })
            .when(!trace.output.is_empty(), |d| {
                d.child(heading("Verification report"))
                    .child(div().id("report").child(code(trace.output.clone(), cx)))
            })
            .when(self.active(), |d| {
                d.child("Waiting for the verification report…")
            })
    }
}

fn heading(text: impl Into<String>) -> Div {
    div()
        .flex_none()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

fn code(text: impl Into<gpui::SharedString>, cx: &App) -> Div {
    let text = text.into();
    h_flex()
        .items_start()
        .flex_none()
        .gap_2()
        .rounded_md()
        .p_2()
        .bg(cx.theme().muted)
        .child(
            div()
                .id("code")
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(13.))
                .line_height(px(20.))
                .child(text.clone()),
        )
        .child(Clipboard::new("copy").value(text))
}
