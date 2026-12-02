//! The downloads popover behind the title bar button: running and recent jobs with their stage,
//! bytes and items, and Cancel. At most [`lodestone_core::RECENT_JOBS`] finished jobs are kept,
//! so the list is short and not virtualised.

use crate::model::AppModel;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, TestSupportExt as _, Window,
    div, px,
};
use lodestone_core::types::JobKind;
use lodestone_core::{JobSnapshot, JobState};

pub struct DownloadsPanel {
    model: Entity<AppModel>,
    _sub: Subscription,
}

impl DownloadsPanel {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&model, |_, _, cx| cx.notify());
        Self { model, _sub: sub }
    }
}

fn mib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_048_576.0)
}

/// "12.3 / 40.0 MiB · 120 / 3000 files"
pub fn job_detail(job: &JobSnapshot) -> Option<String> {
    let bytes = job.bytes.and_then(|(done, total)| match total {
        Some(total) if total > 0 => Some(format!("{} / {} MiB", mib(done), mib(total))),
        _ if done > 0 => Some(format!("{} MiB", mib(done))),
        _ => None,
    });
    let items = job
        .items
        .filter(|(_, total)| *total > 1)
        .map(|(done, total)| format!("{done} / {total} files"));
    match (bytes, items) {
        (Some(b), Some(i)) => Some(format!("{b} · {i}")),
        (b, i) => b.or(i),
    }
}

fn title(job: &JobSnapshot, model: &AppModel) -> String {
    match &job.kind {
        JobKind::Launch { instance } => match model.instance(instance) {
            Some(item) => format!("Launching {}", item.name),
            None => job.title.clone(),
        },
        _ => job.title.clone(),
    }
}

impl DownloadsPanel {
    fn row(&self, job: &JobSnapshot, title: String, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger, success) = (theme.muted_foreground, theme.danger, theme.success);
        let id = job.id;
        let status: AnyElement = match &job.state {
            JobState::Running => {
                let stage = job.stage.clone().unwrap_or_else(|| "Starting".into());
                let detail = job_detail(job);
                v_flex()
                    .gap_1()
                    .child(
                        Progress::new(SharedString::from(format!("job-progress-{}", id.0)))
                            .value(job.fraction().unwrap_or(0.) * 100.)
                            .loading(job.fraction().is_none()),
                    )
                    .child(div().text_xs().text_color(muted).child(match detail {
                        Some(d) => format!("{stage} — {d}"),
                        None => stage,
                    }))
                    .into_any_element()
            }
            JobState::Finished => div()
                .text_xs()
                .text_color(success)
                .child("Done")
                .into_any_element(),
            JobState::Cancelled => div()
                .text_xs()
                .text_color(muted)
                .child("Cancelled")
                .into_any_element(),
            JobState::Failed { message, .. } => div()
                .text_xs()
                .text_color(danger)
                .child(message.clone())
                .into_any_element(),
            _ => div().into_any_element(),
        };
        let model = self.model.clone();
        h_flex()
            .id(SharedString::from(format!("job-{}", id.0)))
            .test_support()
            .gap_3()
            .items_start()
            .py_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().font_semibold().truncate().child(title))
                    .child(status),
            )
            .when(job.state.is_running(), |row| {
                row.child(
                    Button::new(SharedString::from(format!("cancel-job-{}", id.0)))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::Close))
                        .tooltip("Cancel")
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| m.cancel_job(id, cx));
                        }),
                )
            })
            .into_any_element()
    }
}

impl Render for DownloadsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<(JobSnapshot, String)> = {
            let model = self.model.read(cx);
            model
                .jobs()
                .map(|job| (job.clone(), title(job, model)))
                .collect()
        };
        let body: AnyElement = if rows.is_empty() {
            div()
                .py_6()
                .text_sm()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child("Nothing downloading")
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = rows
                .into_iter()
                .map(|(job, title)| self.row(&job, title, cx))
                .collect();
            v_flex().children(rows).into_any_element()
        };
        v_flex()
            .id("downloads-panel")
            .test_support()
            .w(px(360.))
            .max_h(px(420.))
            .overflow_y_scroll()
            .child(div().text_sm().font_semibold().pb_1().child("Downloads"))
            .child(body)
    }
}

/// Running jobs, for the badge on the title bar button.
pub fn running_jobs(model: &AppModel) -> usize {
    model.jobs().filter(|j| j.state.is_running()).count()
}
