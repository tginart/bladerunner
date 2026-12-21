//! Purpose: Open or restore the PR pane for the visible session.
//! Input: A PR target or pane control. Output: Session state and optional fetch effects.

use crate::app::{actions::Effect, agent_view::AgentView, app_view::AppView};
use crate::views::pull_request::{
    Viewer,
    summary::{Control, Display},
};

pub(super) fn open(app: &mut AppView, target: String) -> Vec<Effect> {
    let Some(agent) = local_agent(app) else {
        return vec![];
    };
    let effects = if target.is_empty() && agent.pull_request.is_some() {
        vec![]
    } else {
        vec![fetch(agent, target)]
    };
    if let Some(files) = &mut agent.file_browser {
        files.visible = false;
        files.focused = false;
        files.divider.clear();
    }
    agent
        .pull_request
        .as_mut()
        .expect("PR pane exists")
        .set_display(Display::Column);
    effects
}

/// Purpose: Apply the control to the same PR even when the session has a dashboard popup.
/// Input: The visible session and a user action. Output: Pane state and optional snapshot fetch.
pub(super) fn control(app: &mut AppView, control: Control) -> Vec<Effect> {
    if control == Control::Open {
        return open(app, String::new());
    }
    let Some(agent) = local_agent(app) else {
        return vec![];
    };
    let Some(viewer) = &mut agent.pull_request else {
        return if control == Control::Refresh {
            open(app, String::new())
        } else {
            vec![]
        };
    };
    match control {
        Control::Refresh => {
            let target = viewer.target.clone();
            return vec![fetch(agent, target)];
        }
        Control::Minimize => viewer.set_display(Display::Chip),
        Control::Close => viewer.set_display(Display::Closed),
        Control::Open => unreachable!("open handled above"),
    }
    vec![]
}

/// The local GitHub CLI cannot identify a repository from an SSH path.
fn local_agent(app: &mut AppView) -> Option<&mut AgentView> {
    let id = app.visible_agent_id()?;
    if app.agents.get(&id)?.ssh_link.is_some() {
        app.show_toast("Use /ssh local before you open a pull request");
        return None;
    }
    app.agents.get_mut(&id)
}

fn fetch(agent: &mut AgentView, target: String) -> Effect {
    let mut viewer = Viewer::loading();
    if let Some(previous) = &mut agent.pull_request {
        viewer.set_display(previous.summary.display);
        viewer.layout = previous.layout;
        viewer.column_focused = previous.column_focused;
        viewer.divider = std::mem::take(&mut previous.divider);
        viewer.divider.clear();
    }
    viewer.target = target.clone();
    let request_id = viewer.request_id;
    agent.pull_request = Some(Box::new(viewer));
    Effect::FetchPullRequest {
        agent_id: agent.session.id,
        request_id,
        cwd: agent.session.cwd.clone(),
        target,
    }
}
