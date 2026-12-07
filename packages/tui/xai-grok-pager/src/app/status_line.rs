//! Purpose: Maintain one local status row and a bounded script task.
//! Input: Trusted disk configuration and a snapshot of the visible session.
//! Output: Sanitized status text that cannot outlive its source session.
//! The wire contract and command pump derive from xai-org/grok-build 2bdd1d6 (Apache-2.0).

use std::sync::Arc;
use std::time::{Duration, Instant};

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use xai_grok_status_line::{
    ResolvedStatusLine, StatusLineConfig, StatusLineContext, StatusLineTrigger,
};

use super::agent::AgentId;
use super::app_view::AppView;
use crate::views::status_line::{RowSize, SanitizedText, StatusLineDisplay, StatusLineFrame};

mod command;

const EVENT_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Debug)]
pub(super) enum RunOutcome {
    Output(String),
    Failed { text: String, error: String },
}

/// Purpose: Own the current row and the task that may replace it.
/// Input: A local configuration, source identity, and session context.
/// Output: At most one task and one row for that source.
#[derive(Default)]
pub(crate) struct StatusLineState {
    loaded: bool,
    attached_at: Option<Instant>,
    config: StatusLineConfig,
    source: Option<AgentId>,
    context: Option<StatusLineContext>,
    display: Option<Arc<StatusLineDisplay>>,
    task: Option<tokio::task::JoinHandle<RunOutcome>>,
    last_run: Option<Instant>,
    dirty: bool,
    size: Option<RowSize>,
}

impl Drop for StatusLineState {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl StatusLineState {
    fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    /// Purpose: Read only trusted local layers before a script can execute.
    /// Input: System, managed, and user configuration; no project or remote layer.
    /// Output: The status row configuration, or an inert default after a read error.
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.attached_at = Some(Instant::now());
        match xai_grok_config::ConfigLayers::load() {
            Ok(layers) => {
                let config = layers.effective_config_base();
                if let Some(value) = config.get("ui").and_then(|ui| ui.get("status_line")) {
                    match value.clone().try_into() {
                        Ok(status) => self.config = status,
                        Err(error) => {
                            tracing::warn!(%error, "status line: invalid local configuration")
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "status line: local configuration read failed"),
        }
    }

    /// Schedule frames only while work, a timer, or a live elapsed segment needs them.
    pub(crate) fn needs_ticks(&self) -> bool {
        if self.source.is_none() {
            return false;
        }
        self.task.is_some()
            || self.dirty
            || self.config.refresh_interval().is_some()
            || (self.config.changes_during_a_turn()
                && self
                    .context
                    .as_ref()
                    .is_some_and(|context| context.prompt_id.is_some()))
    }

    pub(crate) fn frame(&self) -> StatusLineFrame {
        if self.source.is_none() || !self.config.reserves_a_row() {
            return StatusLineFrame::Off;
        }
        match &self.display {
            Some(display) => StatusLineFrame::On {
                display: display.clone(),
                padding: self.config.padding(),
            },
            None => StatusLineFrame::Reserved {
                padding: self.config.padding(),
            },
        }
    }

    /// Purpose: Replace obsolete work before it can publish output.
    /// Input: The visible source and its current context.
    /// Output: True when the row needs a new frame.
    fn update(
        &mut self,
        source: Option<AgentId>,
        context: Option<StatusLineContext>,
        elapsed: Option<Duration>,
    ) -> bool {
        self.load();
        let source_changed = self.source != source
            || self
                .context
                .as_ref()
                .and_then(|ctx| ctx.session_id.as_ref())
                != context.as_ref().and_then(|ctx| ctx.session_id.as_ref());
        let cwd_changed =
            self.context.as_ref().map(|ctx| &ctx.cwd) != context.as_ref().map(|ctx| &ctx.cwd);
        let context_changed = self.context != context;
        if source_changed || context_changed {
            // A live usage counter must not starve a valid slow script. Keep one
            // bounded run, then apply the latest coalesced payload on the next run.
            self.dirty = true;
            if source_changed || cwd_changed {
                self.cancel();
                self.display = None;
                self.last_run = None;
            }
            self.source = source;
            self.context = context;
        }
        if source.is_none() {
            self.dirty = false;
            self.cancel();
            return source_changed;
        }
        let mut changed = source_changed;
        if self.task.as_ref().is_some_and(|task| task.is_finished())
            && let Some(mut task) = self.task.take()
        {
            let Poll::Ready(result) =
                Pin::new(&mut task).poll(&mut Context::from_waker(Waker::noop()))
            else {
                self.task = Some(task);
                return changed;
            };
            let text = match result {
                Ok(RunOutcome::Output(text)) => text,
                Ok(RunOutcome::Failed { text, error }) => {
                    tracing::warn!(%error, "status line: script failed");
                    text
                }
                Err(error) => {
                    tracing::warn!(%error, "status line: task failed");
                    "[status line: task failed]".to_owned()
                }
            };
            self.display = Some(Arc::new(StatusLineDisplay::Text(SanitizedText::new(&text))));
            changed = true;
        }
        if let Some(problem) = self.config.problem_to_paint() {
            self.display = Some(Arc::new(StatusLineDisplay::Text(SanitizedText::new(
                problem,
            ))));
            self.dirty = false;
            return changed || context_changed;
        }
        let Some(context) = &self.context else {
            return changed;
        };
        match self.config.resolve() {
            Some(ResolvedStatusLine::Builtin { items }) => {
                let display = StatusLineDisplay::Segments(
                    crate::views::status_line::compose_builtin(context, elapsed, items),
                );
                self.dirty = false;
                if self.display.as_deref() != Some(&display) {
                    self.display = Some(Arc::new(display));
                    changed = true;
                }
            }
            Some(ResolvedStatusLine::Command { command }) => {
                let now = Instant::now();
                let age = self
                    .last_run
                    .map(|last| now.saturating_duration_since(last));
                let refresh_due = self
                    .config
                    .refresh_interval()
                    .is_some_and(|interval| age.is_some_and(|age| age >= interval));
                let due = age.is_none() || age.is_some_and(|age| age >= EVENT_DEBOUNCE);
                if self.task.is_none()
                    && due
                    && (self.dirty || refresh_due || age.is_none())
                    && let Ok(runtime) = tokio::runtime::Handle::try_current()
                {
                    let mut context = context.clone();
                    context.cost.total_duration_ms = self.attached_at.map_or(0, |at| {
                        at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
                    });
                    context.turn = elapsed.map(|elapsed| xai_grok_status_line::StatusLineTurn {
                        started_at_ms: chrono::Utc::now()
                            .timestamp_millis()
                            .saturating_sub(elapsed.as_millis().min(i64::MAX as u128) as i64),
                    });
                    context.trigger = Some(if refresh_due && !self.dirty {
                        StatusLineTrigger::RefreshInterval
                    } else {
                        StatusLineTrigger::State
                    });
                    let command = command.to_owned();
                    let size = self.size.unwrap_or(RowSize::FALLBACK);
                    self.task = Some(runtime.spawn(async move {
                        command::run_status_command(
                            &command,
                            &context,
                            size,
                            command::COMMAND_TIMEOUT,
                        )
                        .await
                    }));
                    self.last_run = Some(now);
                    self.dirty = false;
                }
            }
            None => {
                self.dirty = false;
            }
        }
        changed
    }
}

impl AppView {
    pub(crate) fn tick_status_line(&mut self) -> bool {
        let root = self.active_agent();
        let agent = root.map(|root| {
            root.active_subagent
                .as_ref()
                .and_then(|id| root.subagent_views.get(id).map(Box::as_ref))
                .unwrap_or(root)
        });
        let (source, context, elapsed) = match agent {
            Some(agent) => {
                let mut context = StatusLineContext {
                    cwd: agent.session.cwd.to_string_lossy().into_owned(),
                    ..Default::default()
                };
                context.workspace.current_dir = context.cwd.clone();
                context.session_id = agent.session.session_id.as_ref().map(|id| id.0.to_string());
                context.session_name = agent.display_name.clone();
                context.prompt_id = agent.session.current_prompt_id.clone();
                context.model.id = agent
                    .session
                    .models
                    .current_model_id_str()
                    .map(str::to_owned);
                context.model.display_name = agent.session.models.current_model_name();
                context.version = xai_grok_version::VERSION.to_owned();
                context.workspace.branch = agent.current_branch.clone();
                if let Some(state) = &agent.context_state {
                    context.context_window.context_window_size = Some(state.total);
                    context.context_window.context_tokens = Some(state.used);
                    context.context_window.used_percentage = Some(state.usage_pct);
                    context.context_window.remaining_percentage =
                        Some(100u8.saturating_sub(state.usage_pct));
                    context.context_window.auto_compact_threshold_percent =
                        Some(state.auto_compact_threshold_percent);
                }
                (Some(agent.session.id), Some(context), agent.turn_elapsed())
            }
            None => (None, None, None),
        };
        self.status_line.update(source, context, elapsed)
    }

    /// The row is chrome, so semantic transcript copies never include it.
    pub fn status_line_frame(&self) -> StatusLineFrame {
        self.status_line.frame()
    }

    pub fn set_status_line_width(&mut self, cols: u16) {
        let size = RowSize {
            cols: cols
                .saturating_sub(self.status_line.config.padding().saturating_mul(2))
                .max(1),
            lines: 1,
        };
        if self.status_line.size != Some(size) {
            self.status_line.cancel();
            self.status_line.size = Some(size);
            self.status_line.dirty = true;
        }
    }
}

#[cfg(test)]
pub(crate) fn test_context(cwd: &str) -> StatusLineContext {
    let mut context = StatusLineContext {
        cwd: cwd.to_owned(),
        ..Default::default()
    };
    context.workspace.current_dir = cwd.to_owned();
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(command: &str) -> StatusLineState {
        let mut state = StatusLineState::default();
        state.loaded = true;
        state.config =
            serde_json::from_value(serde_json::json!({"type":"command", "command":command}))
                .unwrap();
        state
    }

    /// Purpose: Verify status updates supply a minimum tick cadence.
    /// Input: An active status row, a loading picker and a live reply.
    /// Output: Fast surfaces retain fast ticks while the status row requires slow ticks.
    #[test]
    fn status_line_tick_demand_never_reduces_fast_surface_cadence() {
        use crate::app::app_view::TickDemand;
        let mut app = crate::app::app_view::tests::test_app_with_agent();
        let id = AgentId(0);
        app.status_line = configured("printf unused-fixture");
        app.status_line.source = Some(id);
        app.status_line.dirty = true;
        assert!(app.status_line.needs_ticks());
        assert_eq!(app.tick_demand(), TickDemand::Slow);
        app.session_picker_content_loading = true;
        assert_eq!(app.tick_demand(), TickDemand::Fast);
        app.session_picker_content_loading = false;
        app.agents
            .get_mut(&id)
            .unwrap()
            .note_streaming_wake_turn("wake-fixture");
        assert_eq!(app.tick_demand(), TickDemand::Fast);
    }

    #[tokio::test]
    async fn source_change_cancels_old_output_and_keeps_a_reserved_row() {
        let mut state = configured("sleep 5; printf old-session");
        let mut context = test_context("/tmp");
        context.session_id = Some("first".to_owned());
        state.update(Some(AgentId(1)), Some(context.clone()), None);
        let task = state.task.as_ref().unwrap().abort_handle();
        assert!(matches!(state.frame(), StatusLineFrame::Reserved { .. }));
        context.session_id = Some("second".to_owned());
        state.update(Some(AgentId(1)), Some(context), None);
        tokio::task::yield_now().await;
        assert!(task.is_finished());
        assert!(state.display.is_none());
        state.update(None, None, None);
        assert!(state.task.is_none());
        assert!(matches!(state.frame(), StatusLineFrame::Off));
    }

    #[tokio::test]
    async fn script_result_is_sanitized_and_event_runs_are_debounced() {
        let mut state = configured("printf 'safe\\033[2J' ");
        let context = test_context("/tmp");
        state.update(Some(AgentId(1)), Some(context.clone()), None);
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            state.update(Some(AgentId(1)), Some(context.clone()), None);
            if state.display.is_some() {
                break;
            }
        }
        assert!(state.display.is_some());
        let first = state.last_run;
        state.dirty = true;
        state.last_run = Some(Instant::now());
        state.update(Some(AgentId(1)), Some(context), None);
        assert!(state.task.is_none());
        assert!(first.is_some());
    }
    #[tokio::test]
    async fn remote_ui_command_cannot_enable_a_local_status_process() {
        let mut app = crate::app::app_view::tests::test_app();
        let id = AgentId(0);
        let mut agent = crate::test_util::make_agent_view(Some("status-session"), "/tmp");
        agent.session.id = id;
        app.agents.insert(id, agent);
        app.active_view = super::super::app_view::ActiveView::Agent(id);
        app.current_ui.status_line = serde_json::from_value(
            serde_json::json!({"type":"command", "command":"printf untrusted-command"}),
        )
        .unwrap();
        app.status_line.loaded = true;
        app.tick_status_line();
        assert!(app.status_line.task.is_none());
        assert!(matches!(app.status_line_frame(), StatusLineFrame::Off));
        assert!(!app.status_line.needs_ticks());
    }
    #[tokio::test]
    async fn streaming_usage_coalesces_without_starving_a_slow_script() {
        let mut state = configured("sleep 0.15; printf confirmed");
        let mut context = test_context("/tmp");
        state.update(Some(AgentId(1)), Some(context.clone()), None);
        let mut tasks = std::collections::HashSet::new();
        let mut painted = false;
        for usage in 0..25 {
            context.context_window.used_percentage = Some(usage);
            context.context_window.context_tokens = Some(u64::from(usage) * 100);
            state.update(Some(AgentId(1)), Some(context.clone()), None);
            if let Some(task) = &state.task {
                tasks.insert(task.id());
            }
            painted |= state.display.is_some();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            painted,
            "the bounded script must finish during metadata updates"
        );
        assert!(
            tasks.len() <= 3,
            "updates must coalesce into bounded launches: {tasks:?}"
        );
        assert!(state.display.is_some());
    }
}
