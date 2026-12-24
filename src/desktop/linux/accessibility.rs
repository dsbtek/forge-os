use std::{collections::HashMap, time::Duration};

use anyhow::{bail, Context, Result};
use atspi::{
    events::{
        focus::FocusEvent,
        object::{ChildrenChangedEvent, SelectionChangedEvent, StateChangedEvent},
    },
    proxy::accessible::{AccessibleProxy, ObjectRefExt},
    proxy::action::ActionProxy,
    proxy::component::ComponentProxy,
    proxy::editable_text::EditableTextProxy,
    proxy::selection::SelectionProxy,
    proxy::text::TextProxy,
    AccessibilityConnection, Event, FocusEvents, ObjectEvents, ObjectRefOwned, Role, State,
};
use futures_util::StreamExt;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::{interval, sleep_until, timeout, Instant, MissedTickBehavior},
};

use crate::desktop::{
    navigation_origin_matches, ElementRefTarget, LaunchTarget, NavigationVerification, Observation,
    ObservedNode, SemanticEvent, SnapshotNode, UiSnapshot, MAX_SEMANTIC_EVENTS,
};

const MAX_SNAPSHOT_NODES: usize = 128;
const MAX_SNAPSHOT_DEPTH: usize = 8;
const MAX_SNAPSHOT_CHILDREN: usize = 24;

const MAX_DEPTH: usize = 5;
const MAX_NODES: usize = 64;
const MAX_CHILDREN_PER_NODE: usize = 16;
const MAX_REGISTERED_APPS: usize = 128;
const MAX_APP_WINDOWS: usize = 16;
const MAX_NAME_CHARS: usize = 160;
const MAX_ANCESTOR_DEPTH: usize = 32;
const MAX_NAVIGATION_TEXT_CHARS: usize = 2048;
const MAX_DOCUMENT_TEXT_CHARS: usize = 64 * 1024;
const MAX_DOCUMENT_SCAN_NODES: usize = 256;
const MAX_DOCUMENT_SCAN_DEPTH: usize = 8;
const MAX_DOCUMENT_SCAN_CHILDREN: usize = 32;
const MAX_TEACHING_SECONDS: u64 = 10 * 60;
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn observe(target: LaunchTarget) -> Result<Observation> {
    timeout(OBSERVATION_TIMEOUT, observe_inner(target))
        .await
        .context("AT-SPI observation timed out after 10 seconds")?
}

pub async fn activate_button(target: LaunchTarget, name: &str) -> Result<()> {
    crate::desktop::validate_accessible_button_name(name)?;
    timeout(OBSERVATION_TIMEOUT, activate_button_inner(target, name))
        .await
        .context("AT-SPI button activation timed out after 10 seconds")?
}

pub async fn type_text(target: LaunchTarget, name: &str, text: &str) -> Result<()> {
    crate::desktop::validate_accessible_text_entry_name(name)?;
    crate::desktop::validate_ui_text(text)?;
    timeout(OBSERVATION_TIMEOUT, type_text_inner(target, name, text))
        .await
        .context("AT-SPI text entry timed out after 10 seconds")?
}

pub async fn verify_navigation(expected_url: &str) -> Result<NavigationVerification> {
    timeout(
        OBSERVATION_TIMEOUT,
        verify_navigation_inner(expected_url, false),
    )
    .await
    .context("Firefox URL-bar verification timed out after 10 seconds")?
}

pub async fn verify_navigation_origin(expected_url: &str) -> Result<NavigationVerification> {
    timeout(
        OBSERVATION_TIMEOUT,
        verify_navigation_inner(expected_url, true),
    )
    .await
    .context("Firefox URL-origin verification timed out after 10 seconds")?
}

pub async fn verify_document_text_contains(
    expected_text: &str,
) -> Result<crate::desktop::DocumentTextVerification> {
    crate::desktop::validate_document_text_match(expected_text)?;
    timeout(
        OBSERVATION_TIMEOUT,
        verify_document_text_contains_inner(expected_text),
    )
    .await
    .context("Writer document-text verification timed out after 10 seconds")?
}

pub async fn verify_window_title(target: LaunchTarget, expected_title: &str) -> Result<bool> {
    crate::desktop::validate_window_title(expected_title)?;
    timeout(
        OBSERVATION_TIMEOUT,
        verify_window_title_inner(target, expected_title),
    )
    .await
    .context("Active-window title verification timed out after 10 seconds")?
}

// --- Phase 3: Generic desktop control over AT-SPI2 ---

pub async fn attach_app(target: LaunchTarget) -> Result<String> {
    timeout(OBSERVATION_TIMEOUT, attach_app_inner(target))
        .await
        .context("AT-SPI attach timed out after 10 seconds")?
}

async fn attach_app_inner(target: LaunchTarget) -> Result<String> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (_, active_window) = resolve_active_window(&connection, target).await?;
    let proxy = active_window
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not inspect the active window")?;
    let title = proxy
        .name()
        .await
        .context("Could not read the active window title")?;
    Ok(bounded_name(&title))
}

pub async fn snapshot_active_window(
    target: LaunchTarget,
    snapshot_id: u64,
) -> Result<(UiSnapshot, HashMap<String, ElementRefTarget>)> {
    timeout(
        OBSERVATION_TIMEOUT,
        snapshot_active_window_inner(target, snapshot_id),
    )
    .await
    .context("AT-SPI UI snapshot timed out after 10 seconds")?
}

async fn snapshot_active_window_inner(
    target: LaunchTarget,
    snapshot_id: u64,
) -> Result<(UiSnapshot, HashMap<String, ElementRefTarget>)> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (_, active_window) = resolve_active_window(&connection, target).await?;
    let win_proxy = active_window
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not inspect active window")?;
    let window_title = bounded_name(
        &win_proxy
            .name()
            .await
            .unwrap_or_else(|_| target.display_name().to_owned()),
    );

    let mut pending = vec![(active_window, 0usize)];
    let mut nodes = Vec::new();
    let mut refs = HashMap::new();
    let mut truncated = false;
    let mut next_elem = 1usize;

    while let Some((reference, depth)) = pending.pop() {
        if reference.is_null() {
            continue;
        }
        let proxy = match reference.as_accessible_proxy(connection.connection()).await {
            Ok(p) => p,
            Err(_) => continue,
        };
        let role = match proxy.get_role().await {
            Ok(r) => r,
            Err(_) => continue,
        };
        // Skip arbitrary web-page DOM content inside Firefox for prompt-injection safety.
        if target == LaunchTarget::Firefox
            && matches!(role, Role::DocumentWeb | Role::DocumentFrame)
        {
            continue;
        }

        let name = proxy.name().await.unwrap_or_default();
        let state = proxy.get_state().await.unwrap_or_default();
        let enabled = state.contains(State::Enabled) && state.contains(State::Sensitive);
        let editable = state.contains(State::Editable);
        let focusable = state.contains(State::Focusable);

        let mut actions = Vec::new();
        if let Some(dest) = reference.name_as_str() {
            if let Ok(action_proxy) = ActionProxy::builder(connection.connection())
                .destination(dest)
                .and_then(|b| b.path(reference.path_as_str()))
            {
                if let Ok(built) = action_proxy.build().await {
                    if let Ok(list) = built.get_actions().await {
                        for act in list.into_iter().take(6) {
                            if !act.name.trim().is_empty() {
                                actions.push(act.name);
                            }
                        }
                    }
                }
            }
        }

        let element_ref = format!("s{snapshot_id}:e{next_elem}");
        next_elem += 1;
        if let Some(bus_name) = reference.name_as_str() {
            refs.insert(
                element_ref.clone(),
                ElementRefTarget {
                    snapshot_id,
                    application: target,
                    bus_name: bus_name.to_owned(),
                    object_path: reference.path_as_str().to_owned(),
                    role: format!("{role:?}"),
                },
            );
        }

        nodes.push(SnapshotNode {
            element_ref,
            depth,
            role: format!("{role:?}"),
            name: bounded_name(&name),
            enabled,
            editable,
            focusable,
            actions,
        });

        let child_count = proxy.child_count().await.unwrap_or(0).max(0) as usize;
        if depth >= MAX_SNAPSHOT_DEPTH {
            if child_count > 0 {
                truncated = true;
            }
            continue;
        }
        let child_limit = child_count.min(MAX_SNAPSHOT_CHILDREN);
        if child_count > child_limit {
            truncated = true;
        }
        let available = MAX_SNAPSHOT_NODES.saturating_sub(nodes.len() + pending.len());
        if child_limit > available {
            truncated = true;
        }
        for index in (0..child_limit.min(available)).rev() {
            if let Ok(child) = proxy.get_child_at_index(index as i32).await {
                if !child.is_null() {
                    pending.push((child, depth + 1));
                }
            }
        }
    }

    Ok((
        UiSnapshot {
            snapshot_id,
            application: target.id(),
            window_title,
            truncated,
            nodes,
        },
        refs,
    ))
}

async fn verify_foreground_and_proxy<'a>(
    connection: &'a AccessibilityConnection,
    target: LaunchTarget,
    entry: &ElementRefTarget,
) -> Result<AccessibleProxy<'a>> {
    let (app_root, _) = resolve_active_window(connection, target).await?;
    let app_bus = app_root
        .name_as_str()
        .context("Active application has no accessibility bus name")?;
    if entry.bus_name != app_bus {
        bail!(
            "Refused action: element target bus does not match active {} window",
            target.display_name()
        );
    }
    let proxy = AccessibleProxy::builder(connection.connection())
        .destination(entry.bus_name.clone())?
        .path(entry.object_path.clone())?
        .build()
        .await
        .context("Could not bind to target element; take a fresh ui.snapshot")?;
    let state = proxy
        .get_state()
        .await
        .context("Could not inspect target element state")?;
    if !state.contains(State::Showing) || !state.contains(State::Visible) {
        bail!("Refused action: target element is no longer visible/showing");
    }
    Ok(proxy)
}

pub async fn click_element(target: LaunchTarget, entry: &ElementRefTarget) -> Result<()> {
    timeout(OBSERVATION_TIMEOUT, click_element_inner(target, entry))
        .await
        .context("AT-SPI click timed out after 10 seconds")?
}

async fn click_element_inner(target: LaunchTarget, entry: &ElementRefTarget) -> Result<()> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let proxy = verify_foreground_and_proxy(&connection, target, entry).await?;
    let state = proxy.get_state().await?;
    if !state.contains(State::Enabled) || !state.contains(State::Sensitive) {
        bail!("Refused ui.click: target element is disabled or insensitive");
    }
    let action_proxy = ActionProxy::builder(connection.connection())
        .destination(entry.bus_name.clone())?
        .path(entry.object_path.clone())?
        .build()
        .await
        .context("Target element does not expose an accessibility action interface")?;
    let actions = action_proxy
        .get_actions()
        .await
        .context("Could not list actions on target element")?;
    let idx = actions
        .iter()
        .position(|a| {
            matches!(
                a.name.to_ascii_lowercase().as_str(),
                "click" | "press" | "activate"
            )
        })
        .or_else(|| (!actions.is_empty()).then_some(0))
        .context("Target element exposes no invokable actions")?;
    action_proxy
        .do_action(idx as i32)
        .await
        .context("Could not invoke accessibility click action")?;
    Ok(())
}

pub async fn type_into_element(
    target: LaunchTarget,
    entry: &ElementRefTarget,
    text: &str,
) -> Result<()> {
    crate::desktop::validate_ui_text(text)?;
    timeout(
        OBSERVATION_TIMEOUT,
        type_into_element_inner(target, entry, text),
    )
    .await
    .context("AT-SPI text entry timed out after 10 seconds")?
}

async fn type_into_element_inner(
    target: LaunchTarget,
    entry: &ElementRefTarget,
    text: &str,
) -> Result<()> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let proxy = verify_foreground_and_proxy(&connection, target, entry).await?;
    let state = proxy.get_state().await?;
    if !state.contains(State::Enabled)
        || !state.contains(State::Sensitive)
        || !state.contains(State::Editable)
    {
        bail!("Refused ui.type: target element is not enabled, sensitive, and editable");
    }
    let editable = EditableTextProxy::builder(connection.connection())
        .destination(entry.bus_name.clone())?
        .path(entry.object_path.clone())?
        .build()
        .await
        .context("Target element does not expose EditableText")?;
    let text_proxy = TextProxy::builder(connection.connection())
        .destination(entry.bus_name.clone())?
        .path(entry.object_path.clone())?
        .build()
        .await
        .context("Target element does not expose Text for readback")?;

    let existing_len = text_proxy.character_count().await.unwrap_or(0).max(0);
    if existing_len == 0 {
        editable
            .set_text_contents(text)
            .await
            .context("Could not set text contents on target element")?;
    } else {
        editable
            .insert_text(existing_len, text, text.chars().count() as i32)
            .await
            .context("Could not insert text into target element")?;
    }
    let new_len = text_proxy.character_count().await.unwrap_or(0).max(0);
    let readback = text_proxy
        .get_text(0, new_len)
        .await
        .context("Could not verify text readback")?;
    if !readback.ends_with(text) {
        bail!("Text readback verification did not match the requested text");
    }
    Ok(())
}

pub async fn focus_element(target: LaunchTarget, entry: &ElementRefTarget) -> Result<()> {
    timeout(OBSERVATION_TIMEOUT, focus_element_inner(target, entry))
        .await
        .context("AT-SPI focus timed out after 10 seconds")?
}

async fn focus_element_inner(target: LaunchTarget, entry: &ElementRefTarget) -> Result<()> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let _ = verify_foreground_and_proxy(&connection, target, entry).await?;
    let component = ComponentProxy::builder(connection.connection())
        .destination(entry.bus_name.clone())?
        .path(entry.object_path.clone())?
        .build()
        .await
        .context("Target element does not expose Component interface")?;
    if !component.grab_focus().await.context("grab_focus failed")? {
        bail!("Target element declined focus");
    }
    Ok(())
}

pub async fn select_element_option(
    target: LaunchTarget,
    entry: &ElementRefTarget,
    option: &str,
) -> Result<()> {
    crate::desktop::validate_accessible_button_name(option)?;
    timeout(
        OBSERVATION_TIMEOUT,
        select_element_option_inner(target, entry, option),
    )
    .await
    .context("AT-SPI select timed out after 10 seconds")?
}

async fn select_element_option_inner(
    target: LaunchTarget,
    entry: &ElementRefTarget,
    option: &str,
) -> Result<()> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let proxy = verify_foreground_and_proxy(&connection, target, entry).await?;
    let child_count = proxy.child_count().await.unwrap_or(0).max(0) as usize;
    let limit = child_count.min(MAX_SNAPSHOT_CHILDREN);
    for idx in 0..limit {
        let child = proxy.get_child_at_index(idx as i32).await?;
        if child.is_null() {
            continue;
        }
        let child_proxy = child.as_accessible_proxy(connection.connection()).await?;
        if child_proxy.name().await.unwrap_or_default().trim() == option {
            if let Ok(sel) = SelectionProxy::builder(connection.connection())
                .destination(entry.bus_name.clone())?
                .path(entry.object_path.clone())?
                .build()
                .await
            {
                if sel.select_child(idx as i32).await.unwrap_or(false) {
                    return Ok(());
                }
            }
            if let Some(dest) = child.name_as_str() {
                if let Ok(act) = ActionProxy::builder(connection.connection())
                    .destination(dest)?
                    .path(child.path_as_str())?
                    .build()
                    .await
                {
                    act.do_action(0).await?;
                    return Ok(());
                }
            }
        }
    }
    bail!("Option '{option}' was not found among selectable children of target element")
}

/// Poll for an active window belonging to `target` up to `max_wait`, supporting Ctrl+C cancellation.
pub async fn wait_for_active_window(target: LaunchTarget, max_wait: Duration) -> Result<bool> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let deadline = Instant::now() + max_wait;
    let mut ticker = interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                return Ok(false);
            }
            _ = ticker.tick() => {
                if resolve_active_window(&connection, target).await.is_ok() {
                    return Ok(true);
                }
                if Instant::now() >= deadline {
                    return Ok(false);
                }
            }
        }
    }
}

async fn verify_navigation_inner(
    expected_url: &str,
    origin_only: bool,
) -> Result<NavigationVerification> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (_, active_window) = resolve_active_window(&connection, LaunchTarget::Firefox).await?;

    let mut pending = vec![(active_window, 0usize, false)];
    let mut inspected_nodes = 0usize;
    let mut address_bar_found = false;

    while let Some((reference, depth, inside_toolbar)) = pending.pop() {
        if reference.is_null() || inspected_nodes >= MAX_NODES {
            continue;
        }
        inspected_nodes += 1;
        let proxy = reference
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect Firefox accessibility state")?;
        let role = proxy
            .get_role()
            .await
            .context("Could not read a Firefox UI element role")?;

        let inside_toolbar = inside_toolbar || role == Role::ToolBar;
        if inside_toolbar && matches!(role, Role::ComboBox | Role::Entry) {
            let name = proxy
                .name()
                .await
                .context("Could not read a Firefox toolbar input label")?;
            if is_firefox_address_bar(role, &name) {
                address_bar_found = true;
                let destination = reference
                    .name_as_str()
                    .context("Firefox address bar has no accessibility bus name")?;
                let text_proxy = TextProxy::builder(connection.connection())
                    .destination(destination)?
                    .path(reference.path_as_str())?
                    .build()
                    .await
                    .context("Could not access Firefox address-bar text")?;
                let character_count = text_proxy
                    .character_count()
                    .await
                    .context("Could not count Firefox address-bar characters")?;
                if character_count < 0 {
                    bail!("Firefox reported a negative address-bar character count");
                }
                if character_count as usize <= MAX_NAVIGATION_TEXT_CHARS {
                    let value = text_proxy
                        .get_text(0, character_count)
                        .await
                        .context("Could not read Firefox address-bar text")?;
                    let matches = if origin_only {
                        navigation_origin_matches(expected_url, &value)
                    } else {
                        navigation_url_matches(expected_url, &value)
                    };
                    if matches {
                        return Ok(NavigationVerification::Verified);
                    }
                }
            }
        }

        if depth >= MAX_DEPTH || matches!(role, Role::DocumentWeb | Role::DocumentFrame) {
            continue;
        }
        let child_count = proxy
            .child_count()
            .await
            .context("Could not count Firefox UI element children")?
            .max(0) as usize;
        let child_limit = child_count.min(MAX_CHILDREN_PER_NODE);
        let available = MAX_NODES.saturating_sub(inspected_nodes + pending.len());
        for index in (0..child_limit.min(available)).rev() {
            let child = proxy
                .get_child_at_index(index as i32)
                .await
                .with_context(|| format!("Could not access Firefox UI child {index}"))?;
            if !child.is_null() {
                pending.push((child, depth + 1, inside_toolbar));
            }
        }
    }

    Ok(if address_bar_found {
        NavigationVerification::Mismatch
    } else {
        NavigationVerification::AddressBarNotFound
    })
}

async fn verify_window_title_inner(target: LaunchTarget, expected_title: &str) -> Result<bool> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (_, active_window) = resolve_active_window(&connection, target).await?;
    let proxy = active_window
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not inspect the selected application's active window")?;
    let actual_title = proxy
        .name()
        .await
        .context("Could not read the selected application's active window title")?;
    Ok(crate::desktop::window_title_matches(
        &actual_title,
        expected_title,
    ))
}

async fn verify_document_text_contains_inner(
    expected_text: &str,
) -> Result<crate::desktop::DocumentTextVerification> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (application_root, active_window) =
        resolve_active_window(&connection, LaunchTarget::Writer)
            .await
            .context("Could not identify the active LibreOffice Writer window")?;
    let application_bus = application_root
        .name_as_str()
        .context("Selected application has no accessibility bus name")?;

    let mut pending = vec![(active_window, 0usize)];
    let mut document_text_nodes = Vec::new();
    let mut inspected_nodes = 0usize;
    let mut truncated = false;

    while let Some((reference, depth)) = pending.pop() {
        if inspected_nodes >= MAX_DOCUMENT_SCAN_NODES {
            truncated = true;
            break;
        }
        inspected_nodes += 1;
        if reference.is_null() {
            continue;
        }
        let proxy = reference
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect a Writer UI element")?;
        let role = proxy
            .get_role()
            .await
            .context("Could not read a Writer UI element role")?;
        if role == Role::DocumentText {
            document_text_nodes.push(reference);
            continue;
        }
        if matches!(role, Role::DocumentWeb | Role::DocumentFrame) {
            continue;
        }

        let child_count = proxy
            .child_count()
            .await
            .context("Could not count Writer UI element children")?
            .max(0) as usize;
        if depth >= MAX_DOCUMENT_SCAN_DEPTH {
            truncated |= child_count > 0;
            continue;
        }
        let child_limit = child_count.min(MAX_DOCUMENT_SCAN_CHILDREN);
        truncated |= child_count > child_limit;
        let available = MAX_DOCUMENT_SCAN_NODES.saturating_sub(inspected_nodes + pending.len());
        truncated |= child_limit > available;
        for index in (0..child_limit.min(available)).rev() {
            let child = proxy
                .get_child_at_index(index as i32)
                .await
                .with_context(|| format!("Could not access Writer UI child {index}"))?;
            if !child.is_null() {
                pending.push((child, depth + 1));
            }
        }
    }

    if truncated {
        bail!("Writer accessibility tree exceeded the bounded scan; refusing to guess which document to verify");
    }
    if document_text_nodes.is_empty() {
        return Ok(crate::desktop::DocumentTextVerification::DocumentTextNotFound);
    }
    if document_text_nodes.len() != 1 {
        bail!("Expected exactly one accessible Writer document text node; found {}; refusing to guess", document_text_nodes.len());
    }

    let document_text = document_text_nodes
        .pop()
        .expect("candidate count was checked");
    if !belongs_to_active_window(
        &connection,
        &application_root,
        application_bus,
        document_text.clone(),
    )
    .await?
    {
        bail!("The matched Writer document text is no longer in the selected active window");
    }
    let destination = document_text
        .name_as_str()
        .context("Writer document text has no accessibility bus name")?;
    let text_proxy = TextProxy::builder(connection.connection())
        .destination(destination)?
        .path(document_text.path_as_str())?
        .build()
        .await
        .context("Could not access Writer document text")?;
    let character_count = text_proxy
        .character_count()
        .await
        .context("Could not count Writer document characters")?;
    if character_count < 0 {
        bail!("Writer reported a negative document character count");
    }
    if character_count as usize > MAX_DOCUMENT_TEXT_CHARS {
        bail!("Writer document exceeds the {MAX_DOCUMENT_TEXT_CHARS}-character verification limit");
    }
    let document_text = text_proxy
        .get_text(0, character_count)
        .await
        .context("Could not read bounded Writer document text")?;
    Ok(if document_text_matches(&document_text, expected_text) {
        crate::desktop::DocumentTextVerification::Match
    } else {
        crate::desktop::DocumentTextVerification::Mismatch
    })
}

async fn observe_inner(target: LaunchTarget) -> Result<Observation> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (_, active_window) = resolve_active_window(&connection, target).await?;

    let mut pending = vec![(active_window, 0usize)];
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

async fn activate_button_inner(target: LaunchTarget, expected_name: &str) -> Result<()> {
    const MAX_BUTTON_ACTIONS: i32 = 8;

    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (application_root, active_window) = resolve_active_window(&connection, target).await?;
    let application_bus = application_root
        .name_as_str()
        .context("Selected application has no accessibility bus name")?;

    let mut pending = vec![(active_window, 0usize)];
    let mut candidates = Vec::new();
    let mut inspected_nodes = 0usize;
    let mut truncated = false;

    while let Some((reference, depth)) = pending.pop() {
        if inspected_nodes >= MAX_NODES {
            truncated = true;
            break;
        }
        inspected_nodes += 1;
        if reference.is_null() {
            continue;
        }

        let proxy = reference
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect an accessible UI element")?;
        let role = proxy
            .get_role()
            .await
            .context("Could not read an accessible UI element role")?;
        if matches!(role, Role::DocumentWeb | Role::DocumentFrame) {
            continue;
        }
        if role == Role::Button {
            let name = proxy
                .name()
                .await
                .context("Could not read an accessible button name")?;
            if name == expected_name {
                candidates.push(reference.clone());
            }
        }

        let child_count = proxy
            .child_count()
            .await
            .context("Could not count accessible UI element children")?
            .max(0) as usize;
        if depth >= MAX_DEPTH {
            truncated |= child_count > 0;
            continue;
        }

        let child_limit = child_count.min(MAX_CHILDREN_PER_NODE);
        truncated |= child_count > child_limit;
        let available = MAX_NODES.saturating_sub(inspected_nodes + pending.len());
        truncated |= child_limit > available;
        for index in (0..child_limit.min(available)).rev() {
            let child = proxy
                .get_child_at_index(index as i32)
                .await
                .with_context(|| format!("Could not access UI child {index}"))?;
            if !child.is_null() {
                pending.push((child, depth + 1));
            }
        }
    }

    if truncated {
        bail!("Accessibility tree exceeded the bounded scan; refusing to guess which button to activate");
    }
    if candidates.len() != 1 {
        bail!(
            "Expected exactly one button named {}; found {}; refusing to guess",
            serde_json::to_string(expected_name)?,
            candidates.len()
        );
    }

    let button = candidates.pop().expect("candidate count was checked");
    if !belongs_to_active_window(
        &connection,
        &application_root,
        application_bus,
        button.clone(),
    )
    .await?
    {
        bail!("The matched button is no longer in the selected application's active window");
    }

    let button_proxy = button
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not recheck the selected button")?;
    if button_proxy
        .get_role()
        .await
        .context("Could not recheck the selected button role")?
        != Role::Button
        || button_proxy
            .name()
            .await
            .context("Could not recheck the selected button name")?
            != expected_name
    {
        bail!("The selected button changed before activation; refusing to continue");
    }
    let state = button_proxy
        .get_state()
        .await
        .context("Could not recheck the selected button state")?;
    if !state.contains(State::Enabled)
        || !state.contains(State::Sensitive)
        || !state.contains(State::Visible)
        || !state.contains(State::Showing)
    {
        bail!("The selected button is not visible, enabled, and sensitive");
    }

    let destination = button
        .name_as_str()
        .context("Selected button has no accessibility bus name")?;
    let action_proxy = ActionProxy::builder(connection.connection())
        .destination(destination)?
        .path(button.path_as_str())?
        .build()
        .await?;
    let action_count = action_proxy
        .n_actions()
        .await
        .context("Could not inspect the selected button actions")?;
    if action_count < 1 || action_count > MAX_BUTTON_ACTIONS {
        bail!("Selected button exposes an unsupported number of accessibility actions");
    }

    let mut click_index = None;
    for index in 0..action_count {
        if action_proxy
            .get_name(index)
            .await
            .context("Could not read a button accessibility action name")?
            .eq_ignore_ascii_case("click")
        {
            if click_index.replace(index).is_some() {
                bail!("Selected button exposes multiple click actions; refusing to guess");
            }
        }
    }
    let click_index = click_index.context("Selected button does not expose a click action")?;
    if !action_proxy
        .do_action(click_index)
        .await
        .context("Could not activate the selected button")?
    {
        bail!("The accessibility service declined the button click action");
    }
    Ok(())
}

async fn type_text_inner(target: LaunchTarget, expected_name: &str, text: &str) -> Result<()> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (application_root, active_window) = resolve_active_window(&connection, target).await?;
    let application_bus = application_root
        .name_as_str()
        .context("Selected application has no accessibility bus name")?;

    let mut pending = vec![(active_window, 0usize)];
    let mut candidates = Vec::new();
    let mut inspected_nodes = 0usize;
    let mut truncated = false;

    while let Some((reference, depth)) = pending.pop() {
        if inspected_nodes >= MAX_NODES {
            truncated = true;
            break;
        }
        inspected_nodes += 1;
        if reference.is_null() {
            continue;
        }

        let proxy = reference
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect an accessible UI element")?;
        let role = proxy
            .get_role()
            .await
            .context("Could not read an accessible UI element role")?;
        if matches!(role, Role::DocumentWeb | Role::DocumentFrame) {
            continue;
        }
        if role == Role::Entry {
            let name = proxy
                .name()
                .await
                .context("Could not read an accessible text-entry name")?;
            if name == expected_name {
                candidates.push(reference.clone());
            }
        }

        let child_count = proxy
            .child_count()
            .await
            .context("Could not count accessible UI element children")?
            .max(0) as usize;
        if depth >= MAX_DEPTH {
            truncated |= child_count > 0;
            continue;
        }

        let child_limit = child_count.min(MAX_CHILDREN_PER_NODE);
        truncated |= child_count > child_limit;
        let available = MAX_NODES.saturating_sub(inspected_nodes + pending.len());
        truncated |= child_limit > available;
        for index in (0..child_limit.min(available)).rev() {
            let child = proxy
                .get_child_at_index(index as i32)
                .await
                .with_context(|| format!("Could not access UI child {index}"))?;
            if !child.is_null() {
                pending.push((child, depth + 1));
            }
        }
    }

    if truncated {
        bail!(
            "Accessibility tree exceeded the bounded scan; refusing to guess which entry to fill"
        );
    }
    if candidates.len() != 1 {
        bail!(
            "Expected exactly one text-entry field named {}; found {}; refusing to guess",
            serde_json::to_string(expected_name)?,
            candidates.len()
        );
    }

    let entry = candidates.pop().expect("candidate count was checked");
    if !belongs_to_active_window(
        &connection,
        &application_root,
        application_bus,
        entry.clone(),
    )
    .await?
    {
        bail!(
            "The matched text-entry field is no longer in the selected application's active window"
        );
    }

    let entry_proxy = entry
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not recheck the selected text-entry field")?;
    if entry_proxy
        .get_role()
        .await
        .context("Could not recheck the selected text-entry field role")?
        != Role::Entry
        || entry_proxy
            .name()
            .await
            .context("Could not recheck the selected text-entry field name")?
            != expected_name
    {
        bail!("The selected text-entry field changed before input; refusing to continue");
    }
    let state = entry_proxy
        .get_state()
        .await
        .context("Could not recheck the selected text-entry field state")?;
    if !state.contains(State::Editable)
        || !state.contains(State::Enabled)
        || !state.contains(State::Sensitive)
        || !state.contains(State::Visible)
        || !state.contains(State::Showing)
        || state.contains(State::MultiLine)
    {
        bail!(
            "The selected text-entry field is not an enabled, visible, single-line editable field"
        );
    }

    let destination = entry
        .name_as_str()
        .context("Selected text-entry field has no accessibility bus name")?;
    let text_proxy = TextProxy::builder(connection.connection())
        .destination(destination)?
        .path(entry.path_as_str())?
        .build()
        .await
        .context("Selected text-entry field does not expose accessible text")?;
    let current_characters = text_proxy
        .character_count()
        .await
        .context("Could not check whether the selected text-entry field is empty")?;
    if current_characters != 0 {
        bail!("Selected text-entry field is not empty; refusing to replace existing contents");
    }

    let editable_text_proxy = EditableTextProxy::builder(connection.connection())
        .destination(destination)?
        .path(entry.path_as_str())?
        .build()
        .await
        .context("Selected text-entry field does not expose editable text")?;
    if !editable_text_proxy
        .set_text_contents(text)
        .await
        .context("Could not enter text into the selected field")?
    {
        bail!("The accessibility service declined the text-entry request");
    }

    let entered_characters = text_proxy
        .character_count()
        .await
        .context("Could not verify text entered into the selected field")?;
    if entered_characters < 0 || entered_characters as usize != text.chars().count() {
        bail!("Text-entry verification found a different character count than the reviewed input");
    }
    let entered_text = text_proxy
        .get_text(0, entered_characters)
        .await
        .context("Could not read back the entered text for verification")?;
    if entered_text != text {
        bail!("Text-entry verification did not match the reviewed input");
    }
    Ok(())
}

pub async fn record_teaching(target: LaunchTarget) -> Result<Option<Vec<SemanticEvent>>> {
    let connection = AccessibilityConnection::new()
        .await
        .context("Could not connect to the Linux accessibility bus")?;
    let (application_root, _) = timeout(
        OBSERVATION_TIMEOUT,
        resolve_active_window(&connection, target),
    )
    .await
    .context("Timed out while locating the selected application's active window")??;
    let application_bus = application_root
        .name_as_str()
        .context("Selected application has no accessibility bus name")?
        .to_owned();

    connection
        .register_event::<FocusEvent>()
        .await
        .context("Could not register for accessibility focus events")?;
    connection
        .register_event::<StateChangedEvent>()
        .await
        .context("Could not register for accessibility state events")?;
    connection
        .register_event::<SelectionChangedEvent>()
        .await
        .context("Could not register for accessibility selection events")?;
    connection
        .register_event::<ChildrenChangedEvent>()
        .await
        .context("Could not register for accessibility tree-change events")?;

    eprintln!(
        "TEACHING ACTIVE for {}. Only focus/state/selection/tree events in its active window are recorded. Enter pause, resume, stop, or cancel.",
        target.display_name()
    );
    let capture = capture_events(
        &connection,
        &application_root,
        &application_bus,
        target.display_name(),
    )
    .await;
    let cleanup = deregister_teaching_events(&connection).await;

    match (capture, cleanup) {
        (Ok(events), Ok(())) => Ok(events),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error.context("Could not stop AT-SPI teaching event capture")),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "Could not deregister AT-SPI events cleanly: {cleanup_error:#}"
        ))),
    }
}

async fn resolve_active_window(
    connection: &AccessibilityConnection,
    target: LaunchTarget,
) -> Result<(ObjectRefOwned, ObjectRefOwned)> {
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

    Ok((application_root, active_windows.remove(0)))
}

async fn capture_events(
    connection: &AccessibilityConnection,
    application_root: &ObjectRefOwned,
    application_bus: &str,
    application_label: &str,
) -> Result<Option<Vec<SemanticEvent>>> {
    let deadline = Instant::now() + Duration::from_secs(MAX_TEACHING_SECONDS);
    let mut status = interval(Duration::from_secs(15));
    status.set_missed_tick_behavior(MissedTickBehavior::Skip);
    status.tick().await;
    let event_stream = connection.event_stream();
    tokio::pin!(event_stream);
    let mut terminal = BufReader::new(tokio::io::stdin());
    let mut input = String::new();
    let mut paused = false;
    let mut recorded = Vec::new();

    loop {
        input.clear();
        tokio::select! {
            read = terminal.read_line(&mut input) => {
                if read.context("Could not read teaching control from terminal")? == 0 {
                    eprintln!("Teaching cancelled; temporary events discarded.");
                    return Ok(None);
                }
                match parse_teaching_command(&input) {
                    TeachingCommand::Pause => {
                        paused = true;
                        eprintln!("TEACHING PAUSED. Enter resume, stop, or cancel.");
                    }
                    TeachingCommand::Resume => {
                        paused = false;
                        eprintln!("TEACHING ACTIVE. Enter pause, stop, or cancel.");
                    }
                    TeachingCommand::Stop => break,
                    TeachingCommand::Cancel => {
                        eprintln!("Teaching cancelled; temporary events discarded.");
                        return Ok(None);
                    }
                    TeachingCommand::Invalid => {
                        eprintln!("Enter pause, resume, stop, or cancel.");
                    }
                }
            }
            event = event_stream.next() => {
                let event = event.context("AT-SPI teaching event stream ended")?
                    .context("Could not read an AT-SPI teaching event")?;
                if paused {
                    continue;
                }
                let Some((kind, item, detail)) = semantic_event_parts(event) else {
                    continue;
                };
                let event = timeout(
                    OBSERVATION_TIMEOUT,
                    read_semantic_event(connection, application_root, application_bus, kind, item, detail),
                )
                .await
                .context("Timed out while inspecting a teaching event")??;
                if let Some(event) = event {
                    recorded.push(event);
                    if recorded.len() == MAX_SEMANTIC_EVENTS {
                        eprintln!("Teaching stopped at the {}-event limit.", MAX_SEMANTIC_EVENTS);
                        break;
                    }
                }
            }
            _ = sleep_until(deadline) => {
                eprintln!("Teaching stopped at the 10-minute limit.");
                break;
            }
            _ = status.tick() => {
                if paused {
                    eprintln!("TEACHING PAUSED for {} ({} semantic events). Enter resume, stop, or cancel.",
                        application_label, recorded.len());
                } else {
                    eprintln!("TEACHING ACTIVE for {} ({} semantic events). Enter pause, resume, stop, or cancel.",
                        application_label, recorded.len());
                }
            }
        }
    }

    eprintln!(
        "Teaching stopped; {} temporary semantic events captured.",
        recorded.len()
    );
    Ok(Some(recorded))
}

async fn read_semantic_event(
    connection: &AccessibilityConnection,
    application_root: &ObjectRefOwned,
    application_bus: &str,
    kind: &'static str,
    item: ObjectRefOwned,
    detail: Option<String>,
) -> Result<Option<SemanticEvent>> {
    if item.is_null()
        || item.name_as_str() != Some(application_bus)
        || !belongs_to_active_window(connection, application_root, application_bus, item.clone())
            .await?
    {
        return Ok(None);
    }

    let proxy = item
        .as_accessible_proxy(connection.connection())
        .await
        .context("Could not access an event's UI element")?;
    let name = proxy
        .name()
        .await
        .context("Could not read an event's accessible name")?;
    let role = proxy
        .get_role()
        .await
        .context("Could not read an event's accessible role")?;
    Ok(Some(SemanticEvent {
        kind: kind.to_owned(),
        role: format!("{role:?}"),
        name: (!name.is_empty()).then(|| bounded_name(&name)),
        detail,
    }))
}

async fn belongs_to_active_window(
    connection: &AccessibilityConnection,
    application_root: &ObjectRefOwned,
    application_bus: &str,
    item: ObjectRefOwned,
) -> Result<bool> {
    let application_path = application_root.path_as_str();
    let mut current = item;
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if current.is_null() || current.name_as_str() != Some(application_bus) {
            return Ok(false);
        }
        let proxy = current
            .as_accessible_proxy(connection.connection())
            .await
            .context("Could not inspect a teaching event's parent")?;
        let parent = proxy
            .parent()
            .await
            .context("Could not inspect a teaching event's parent")?;
        if parent.is_null() || parent.name_as_str() != Some(application_bus) {
            return Ok(false);
        }
        if parent.path_as_str() == application_path {
            let state = proxy
                .get_state()
                .await
                .context("Could not verify the teaching event's active window")?;
            return Ok(state.contains(State::Active));
        }
        current = parent;
    }
    Ok(false)
}

fn semantic_event_parts(event: Event) -> Option<(&'static str, ObjectRefOwned, Option<String>)> {
    match event {
        Event::Focus(FocusEvents::Focus(event)) => Some(("focus", event.item, None)),
        Event::Object(ObjectEvents::StateChanged(event)) => Some((
            "state_changed",
            event.item,
            Some(format!("{:?}={}", event.state, event.enabled)),
        )),
        Event::Object(ObjectEvents::SelectionChanged(event)) => {
            Some(("selection_changed", event.item, None))
        }
        Event::Object(ObjectEvents::ChildrenChanged(event)) => Some((
            "children_changed",
            event.item,
            Some(format!("{:?}", event.operation)),
        )),
        _ => None,
    }
}

async fn deregister_teaching_events(connection: &AccessibilityConnection) -> Result<()> {
    let mut errors = Vec::new();
    if let Err(error) = connection.deregister_event::<FocusEvent>().await {
        errors.push(format!("focus: {error:#}"));
    }
    if let Err(error) = connection.deregister_event::<StateChangedEvent>().await {
        errors.push(format!("state: {error:#}"));
    }
    if let Err(error) = connection.deregister_event::<SelectionChangedEvent>().await {
        errors.push(format!("selection: {error:#}"));
    }
    if let Err(error) = connection.deregister_event::<ChildrenChangedEvent>().await {
        errors.push(format!("tree: {error:#}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("Failed to deregister AT-SPI events: {}", errors.join("; "))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TeachingCommand {
    Pause,
    Resume,
    Stop,
    Cancel,
    Invalid,
}

fn parse_teaching_command(input: &str) -> TeachingCommand {
    match input.trim().to_ascii_lowercase().as_str() {
        "pause" => TeachingCommand::Pause,
        "resume" => TeachingCommand::Resume,
        "stop" => TeachingCommand::Stop,
        "cancel" => TeachingCommand::Cancel,
        _ => TeachingCommand::Invalid,
    }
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
        let prefix: String = bounded.chars().take(MAX_NAME_CHARS - 3).collect();
        format!("{prefix}...")
    } else if bounded.is_empty() {
        "(unnamed)".to_owned()
    } else {
        bounded
    }
}

fn is_firefox_address_bar(role: Role, name: &str) -> bool {
    if !matches!(role, Role::ComboBox | Role::Entry) || name.chars().count() > MAX_NAME_CHARS {
        return false;
    }

    let name = name.trim().to_ascii_lowercase();
    matches!(
        name.as_str(),
        "address bar"
            | "location bar"
            | "search or enter address"
            | "search or enter url"
            | "search with google or enter address"
    )
}

fn navigation_url_matches(expected_url: &str, observed_text: &str) -> bool {
    crate::desktop::normalize_navigation_url(observed_text.trim())
        .is_ok_and(|normalized| normalized == expected_url)
}

fn document_text_matches(document_text: &str, expected_text: &str) -> bool {
    document_text.contains(expected_text)
}

#[cfg(test)]
mod tests {
    use super::{
        bounded_name, document_text_matches, is_firefox_address_bar, navigation_url_matches,
        parse_teaching_command, target_matches_name, TeachingCommand, MAX_NAME_CHARS,
    };
    use crate::desktop::LaunchTarget;
    use atspi::Role;

    #[test]
    fn target_matching_is_limited_to_allow_listed_app_names() {
        assert!(target_matches_name(
            LaunchTarget::Firefox,
            "Mozilla Firefox"
        ));
        assert!(target_matches_name(LaunchTarget::Writer, "LibreOffice"));
        assert!(target_matches_name(LaunchTarget::Writer, "soffice"));
        assert!(!target_matches_name(LaunchTarget::Firefox, "Google Chrome"));
        assert!(!target_matches_name(LaunchTarget::Writer, "Firefox"));
    }

    #[test]
    fn accessible_names_are_bounded_and_empty_names_are_explicit() {
        let long_name = "x".repeat(MAX_NAME_CHARS + 1);
        let bounded = bounded_name(&long_name);
        assert_eq!(bounded.chars().count(), MAX_NAME_CHARS);
        assert!(bounded.ends_with("..."));
        assert_eq!(bounded_name(""), "(unnamed)");
        assert_eq!(bounded_name("Save"), "Save");
    }

    #[test]
    fn address_bar_matching_requires_a_text_entry_role_and_address_label() {
        assert!(is_firefox_address_bar(
            Role::ComboBox,
            "Search with Google or enter address"
        ));
        assert!(is_firefox_address_bar(Role::Entry, "Address bar"));
        assert!(!is_firefox_address_bar(Role::Text, "Address bar"));
        assert!(!is_firefox_address_bar(Role::ComboBox, "Search"));
        assert!(!is_firefox_address_bar(
            Role::Entry,
            "Delivery address search"
        ));
    }

    #[test]
    fn navigation_verification_requires_an_exact_normalized_url_match() {
        assert!(navigation_url_matches(
            "https://example.com/path",
            "https://example.com/path"
        ));
        assert!(!navigation_url_matches(
            "https://example.com/path",
            "https://example.com/other"
        ));
        assert!(!navigation_url_matches(
            "https://example.com/path",
            "Search the web"
        ));
    }

    #[test]
    fn document_text_verification_matches_only_the_reviewed_phrase() {
        assert!(document_text_matches(
            "Meeting notes: decision confirmed — next steps assigned.",
            "decision confirmed"
        ));
        assert!(!document_text_matches(
            "Meeting notes: decision confirmed — next steps assigned.",
            "decisions confirmed"
        ));
    }

    #[test]
    fn teaching_controls_are_explicit_and_unrecognized_input_does_not_stop_capture() {
        assert_eq!(parse_teaching_command("pause\n"), TeachingCommand::Pause);
        assert_eq!(parse_teaching_command("RESUME\n"), TeachingCommand::Resume);
        assert_eq!(parse_teaching_command("stop\n"), TeachingCommand::Stop);
        assert_eq!(parse_teaching_command("cancel\n"), TeachingCommand::Cancel);
        assert_eq!(parse_teaching_command(""), TeachingCommand::Invalid);
    }
}
