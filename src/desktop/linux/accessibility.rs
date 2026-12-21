use std::time::Duration;

use anyhow::{bail, Context, Result};
use atspi::{proxy::accessible::ObjectRefExt, AccessibilityConnection, State};
use tokio::time::timeout;

use crate::desktop::{LaunchTarget, Observation, ObservedNode};

const MAX_DEPTH: usize = 5;
const MAX_NODES: usize = 64;
const MAX_CHILDREN_PER_NODE: usize = 16;
const MAX_REGISTERED_APPS: usize = 128;
const MAX_APP_WINDOWS: usize = 16;
const MAX_NAME_CHARS: usize = 160;
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn observe(target: LaunchTarget) -> Result<Observation> {
    timeout(OBSERVATION_TIMEOUT, observe_inner(target))
        .await
        .context("AT-SPI observation timed out after 10 seconds")?
}

async fn observe_inner(target: LaunchTarget) -> Result<Observation> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let registry_root = connection
        .root_accessible_on_registry()
        .await
        .context("Could not access the AT-SPI application registry")?;
    let application_count = registry_root
        .child_count()
        .await
        .context("Could not count registered accessibility applications")?
        .max(0) as usize;
    if application_count > MAX_REGISTERED_APPS {
        bail!("Too many registered accessibility applications to inspect safely");
    }

    let mut application_root = None;
    for index in 0..application_count {
        let application = registry_root
            .get_child_at_index(index as i32)
            .await
            .with_context(|| format!("Could not inspect registered application {index}"))?;
        if application.is_null() {
            continue;
        }
        let proxy = application
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect an accessibility application name")?;
        let name = proxy
            .name()
            .await
            .context("Could not read an accessibility application name")?;
        if target_matches_name(target, &name) {
            application_root = Some(application);
            break;
        }
    }

    let application_root = application_root.with_context(|| {
        format!(
            "{} is not registered on the accessibility bus; launch it first and ensure accessibility support is enabled",
            target.display_name()
        )
    })?;
    let root_proxy = application_root
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not access the selected application's accessibility tree")?;
    let window_count = root_proxy
        .child_count()
        .await
        .context("Could not count windows in the selected application")?
        .max(0) as usize;
    if window_count > MAX_APP_WINDOWS {
        bail!(
            "The selected application has more than {MAX_APP_WINDOWS} windows; refusing an unbounded active-window scan"
        );
    }

    let mut active_windows = Vec::new();
    for index in 0..window_count {
        let window = root_proxy
            .get_child_at_index(index as i32)
            .await
            .with_context(|| format!("Could not inspect application window {index}"))?;
        if window.is_null() {
            continue;
        }
        let proxy = window
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect an application window")?;
        let state = proxy
            .get_state()
            .await
            .context("Could not inspect application window state")?;
        if state.contains(State::Active) {
            active_windows.push(window);
        }
    }

    if active_windows.len() != 1 {
        bail!(
            "Expected one active {} window, found {}; focus the target application and try again",
            target.display_name(),
            active_windows.len()
        );
    }

    let mut pending = vec![(active_windows.remove(0), 0usize)];
    let mut nodes = Vec::new();
    let mut truncated = false;

    while let Some((reference, depth)) = pending.pop() {
        if reference.is_null() {
            continue;
        }
        let proxy = reference
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect an accessible UI element")?;
        let name = proxy
            .name()
            .await
            .context("Could not read an accessible UI element name")?;
        let role = proxy
            .get_role()
            .await
            .context("Could not read an accessible UI element role")?;
        nodes.push(ObservedNode {
            depth,
            role: format!("{role:?}"),
            name: bounded_name(&name),
        });

        if depth >= MAX_DEPTH {
            if proxy
                .child_count()
                .await
                .context("Could not count accessible UI element children")?
                > 0
            {
                truncated = true;
            }
            continue;
        }

        let child_count = proxy
            .child_count()
            .await
            .context("Could not count accessible UI element children")?
            .max(0) as usize;
        let child_limit = child_count.min(MAX_CHILDREN_PER_NODE);
        if child_count > child_limit {
            truncated = true;
        }

        let available = MAX_NODES.saturating_sub(nodes.len() + pending.len());
        if child_limit > available {
            truncated = true;
        }
        let child_limit = child_limit.min(available);
        for index in (0..child_limit).rev() {
            let child = proxy
                .get_child_at_index(index as i32)
                .await
                .with_context(|| format!("Could not access UI child {index}"))?;
            if !child.is_null() {
                pending.push((child, depth + 1));
            }
        }
    }

    Ok(Observation {
        application: target.display_name(),
        notice: "Read-only accessibility names and roles from the active window. ForgeOS does not store or send this result.",
        truncated,
        nodes,
    })
}

fn target_matches_name(target: LaunchTarget, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    match target {
        LaunchTarget::Firefox => name.contains("firefox"),
        LaunchTarget::Writer => {
            name.contains("libreoffice") || name.contains("soffice") || name.contains("writer")
        }
    }
}

fn bounded_name(name: &str) -> String {
    let mut chars = name.chars();
    let bounded: String = chars.by_ref().take(MAX_NAME_CHARS).collect();
    if chars.next().is_some() {
        format!("{bounded}...")
    } else if bounded.is_empty() {
        "(unnamed)".to_owned()
    } else {
        bounded
    }
}

#[cfg(test)]
mod tests {
    use super::{bounded_name, target_matches_name, MAX_NAME_CHARS};
    use crate::desktop::LaunchTarget;

    #[test]
    fn target_matching_is_limited_to_allow_listed_app_names() {
        assert!(target_matches_name(LaunchTarget::Firefox, "Mozilla Firefox"));
        assert!(target_matches_name(LaunchTarget::Writer, "LibreOffice"));
        assert!(target_matches_name(LaunchTarget::Writer, "soffice"));
        assert!(!target_matches_name(LaunchTarget::Firefox, "Google Chrome"));
        assert!(!target_matches_name(LaunchTarget::Writer, "Firefox"));
    }

    #[test]
    fn accessible_names_are_bounded_and_empty_names_are_explicit() {
        let long_name = "x".repeat(MAX_NAME_CHARS + 1);
        let bounded = bounded_name(&long_name);
        assert_eq!(bounded.chars().count(), MAX_NAME_CHARS + 3);
        assert!(bounded.ends_with("..."));
        assert_eq!(bounded_name(""), "(unnamed)");
        assert_eq!(bounded_name("Save"), "Save");
    }
}
