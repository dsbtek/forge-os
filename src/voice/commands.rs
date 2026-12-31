use serde::Serialize;

/// Parsed voice command intent produced from a user's spoken transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VoiceCommand {
    /// End the current interactive voice session.
    Dismiss,
    /// Approve a currently pending high-risk tool approval.
    ApprovePending,
    /// Deny a currently pending tool approval.
    DenyPending,
    /// Cancel currently active background tasks.
    CancelActiveTasks,
    /// Speak a concise status summary of active/recent tasks.
    CheckStatus,
    /// Mute the microphone immediately.
    MuteMic,
    /// Repeat the last spoken supervisor response.
    RepeatLastReply,
    /// Speak a brief overview of supported voice commands.
    VoiceHelp,
    /// Search local memory directly and speak the results.
    MemorySearch { query: String },
    /// Delegate a normalized action or conversational request to the Supervisor Agent.
    SupervisorTask {
        instruction: String,
        acknowledgement: String,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceCommandDoc {
    pub phrase: &'static str,
    pub action: &'static str,
}

/// Public catalog of built-in voice commands surfaced in the UI and spoken by `VoiceHelp`.
pub fn voice_command_catalog() -> Vec<VoiceCommandDoc> {
    vec![
        VoiceCommandDoc {
            phrase: "Open Firefox / Open LibreOffice Writer",
            action: "Launch an allow-listed desktop application",
        },
        VoiceCommandDoc {
            phrase: "Go to <website> / Open website <site>",
            action: "Navigate to a URL in Firefox",
        },
        VoiceCommandDoc {
            phrase: "Search for <topic> / Look up <topic>",
            action: "Run a web search and speak back the summary",
        },
        VoiceCommandDoc {
            phrase: "Check git status / List files / Run command <cmd>",
            action: "Delegate workspace inspection or shell actions",
        },
        VoiceCommandDoc {
            phrase: "Search memory for <query>",
            action: "Query local ForgeOS memory and read matches aloud",
        },
        VoiceCommandDoc {
            phrase: "Approve / Deny / Cancel task",
            action: "Respond to pending approvals or cancel active work",
        },
        VoiceCommandDoc {
            phrase: "Status / Repeat / Mute / Help",
            action: "Check agent status, replay last reply, mute mic, or list commands",
        },
    ]
}

fn normalize_phrase(text: &str) -> String {
    let cleaned: String = text
        .to_ascii_lowercase()
        .chars()
        .filter(|&c| c != '\'' && c != '\u{2019}')
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns true when the spoken phrase is a polite session dismissal.
pub fn is_voice_dismiss_phrase(text: &str) -> bool {
    let trimmed = normalize_phrase(text);
    matches!(
        trimmed.as_str(),
        "no" | "nope"
            | "nothing"
            | "nothing else"
            | "no thanks"
            | "no thank you"
            | "thanks"
            | "thank you"
            | "done"
            | "that is all"
            | "thats all"
            | "stop"
            | "cancel"
            | "never mind"
            | "nevermind"
            | "bye"
            | "goodbye"
    )
}

/// Parse a raw spoken transcript into a structured `VoiceCommand`.
/// When `has_pending_approval` is true, short confirmation words ("yes", "approve", "no", "deny")
/// resolve the pending approval directly.
pub fn parse_voice_command(raw: &str, has_pending_approval: bool) -> Option<VoiceCommand> {
    let trimmed_raw = raw.trim();
    if trimmed_raw.is_empty() {
        return None;
    }
    let norm = normalize_phrase(trimmed_raw);
    if norm.is_empty() {
        return None;
    }

    // 1. Contextual approval responses when an approval prompt is active.
    if has_pending_approval {
        if matches!(
            norm.as_str(),
            "yes"
                | "yeah"
                | "yep"
                | "sure"
                | "ok"
                | "okay"
                | "approve"
                | "approve it"
                | "yes approve"
                | "yes go ahead"
                | "yes please"
                | "yes do it"
                | "confirm"
                | "confirmed"
                | "go ahead"
                | "allow"
                | "proceed"
                | "do it"
        ) {
            return Some(VoiceCommand::ApprovePending);
        }
        if matches!(
            norm.as_str(),
            "no" | "nope" | "deny" | "deny it" | "reject" | "decline" | "dont" | "do not"
                | "no deny"
        ) {
            return Some(VoiceCommand::DenyPending);
        }
        if matches!(norm.as_str(), "cancel" | "cancel task" | "abort" | "stop") {
            return Some(VoiceCommand::CancelActiveTasks);
        }
    }

    // 2. Explicit approval / task cancellation commands.
    if matches!(
        norm.as_str(),
        "approve" | "approve it" | "approve task" | "approve action" | "yes approve"
    ) {
        return Some(VoiceCommand::ApprovePending);
    }
    if matches!(
        norm.as_str(),
        "deny" | "deny it" | "deny task" | "reject" | "reject task"
    ) {
        return Some(VoiceCommand::DenyPending);
    }
    if matches!(
        norm.as_str(),
        "cancel task"
            | "cancel the task"
            | "cancel active task"
            | "cancel all tasks"
            | "stop task"
            | "stop the task"
            | "abort"
            | "abort task"
    ) {
        return Some(VoiceCommand::CancelActiveTasks);
    }

    // 3. Session control commands.
    if is_voice_dismiss_phrase(&norm) {
        return Some(VoiceCommand::Dismiss);
    }
    if matches!(
        norm.as_str(),
        "status"
            | "agent status"
            | "check status"
            | "what are you doing"
            | "what is your status"
            | "whats your status"
            | "active tasks"
            | "any active tasks"
    ) {
        return Some(VoiceCommand::CheckStatus);
    }
    if matches!(
        norm.as_str(),
        "mute" | "mute mic" | "mute microphone" | "stop listening"
    ) {
        return Some(VoiceCommand::MuteMic);
    }
    if matches!(
        norm.as_str(),
        "repeat" | "repeat that" | "say that again" | "what did you say"
    ) {
        return Some(VoiceCommand::RepeatLastReply);
    }
    if matches!(
        norm.as_str(),
        "help"
            | "voice commands"
            | "list voice commands"
            | "what can you do"
            | "what commands do you support"
    ) {
        return Some(VoiceCommand::VoiceHelp);
    }

    // 4. Local memory search command.
    for prefix in [
        "search memory for ",
        "search my memory for ",
        "what do you remember about ",
        "check memory for ",
    ] {
        if let Some(rest) = norm.strip_prefix(prefix) {
            let query = rest.trim();
            if !query.is_empty() {
                return Some(VoiceCommand::MemorySearch {
                    query: query.to_owned(),
                });
            }
        }
    }

    // 5. Direct desktop app launch commands.
    if matches!(
        norm.as_str(),
        "open firefox" | "launch firefox" | "start firefox" | "open browser" | "open web browser"
    ) {
        return Some(VoiceCommand::SupervisorTask {
            instruction: "Launch Firefox using app.launch.".to_owned(),
            acknowledgement: "Opening Firefox.".to_owned(),
        });
    }
    if matches!(
        norm.as_str(),
        "open writer"
            | "launch writer"
            | "open libreoffice"
            | "launch libreoffice"
            | "open libreoffice writer"
            | "launch libreoffice writer"
    ) {
        return Some(VoiceCommand::SupervisorTask {
            instruction: "Launch LibreOffice Writer using app.launch.".to_owned(),
            acknowledgement: "Opening LibreOffice Writer.".to_owned(),
        });
    }

    // 6. Direct browser navigation commands.
    for prefix in [
        "go to ",
        "navigate to ",
        "open website ",
        "visit ",
        "browse to ",
    ] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed_raw, prefix) {
            let target = rest.trim().trim_end_matches(|c: char| ".!?,;".contains(c));
            if !target.is_empty() {
                if let Some(url) = normalize_spoken_url(target) {
                    return Some(VoiceCommand::SupervisorTask {
                        instruction: format!("Navigate to {url} in Firefox using browser.navigate."),
                        acknowledgement: format!("Opening {target}."),
                    });
                }
            }
        }
    }

    // 7. Direct web search commands.
    for prefix in [
        "search the web for ",
        "search web for ",
        "web search for ",
        "web search ",
        "search for ",
        "look up ",
        "google ",
    ] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed_raw, prefix) {
            let query = rest.trim().trim_end_matches(|c: char| ".!?,;".contains(c));
            if !query.is_empty() {
                return Some(VoiceCommand::SupervisorTask {
                    instruction: format!(
                        "Search the web for \"{query}\" using web.search and provide a concise spoken-friendly summary of the results."
                    ),
                    acknowledgement: format!("Searching for {query}."),
                });
            }
        }
    }

    // 8. Workspace / shell quick action commands.
    if matches!(norm.as_str(), "git status" | "check git status" | "show git status") {
        return Some(VoiceCommand::SupervisorTask {
            instruction: "Run `git status` in the workspace and give a concise summary.".to_owned(),
            acknowledgement: "Checking git status.".to_owned(),
        });
    }
    if matches!(
        norm.as_str(),
        "list files" | "list workspace files" | "show files" | "show workspace files"
    ) {
        return Some(VoiceCommand::SupervisorTask {
            instruction: "List the files in the workspace root and summarize what is there."
                .to_owned(),
            acknowledgement: "Listing workspace files.".to_owned(),
        });
    }
    for prefix in ["run command ", "execute command "] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed_raw, prefix) {
            let cmd = rest.trim().trim_end_matches(|c: char| ".!?,;".contains(c));
            if !cmd.is_empty() {
                return Some(VoiceCommand::SupervisorTask {
                    instruction: format!(
                        "Run the shell command `{cmd}` in the workspace and summarize the output."
                    ),
                    acknowledgement: "Running that command.".to_owned(),
                });
            }
        }
    }
    for prefix in ["read file ", "open file "] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed_raw, prefix) {
            let path = rest.trim().trim_end_matches(|c: char| ".!?,;".contains(c));
            if !path.is_empty() {
                return Some(VoiceCommand::SupervisorTask {
                    instruction: format!(
                        "Read the workspace file `{path}` and summarize its contents."
                    ),
                    acknowledgement: format!("Reading {path}."),
                });
            }
        }
    }

    // 9. General natural-language Supervisor Agent task.
    Some(VoiceCommand::SupervisorTask {
        instruction: trimmed_raw.to_owned(),
        acknowledgement: "On it.".to_owned(),
    })
}

fn strip_prefix_case_insensitive<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() {
        return None;
    }
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        input.get(prefix.len()..)
    } else {
        None
    }
}

/// Convert spoken domain strings like "github dot com" or "example.com" into an https:// URL.
fn normalize_spoken_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(trimmed.to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let replaced = lower
        .replace(" dot ", ".")
        .replace(" slash ", "/")
        .replace(" colon ", ":");
    let compact: String = replaced.split_whitespace().collect::<Vec<_>>().join("");
    if compact.contains('.') && !compact.starts_with('.') && !compact.ends_with('.') {
        Some(format!("https://{compact}"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{is_voice_dismiss_phrase, parse_voice_command, VoiceCommand};

    #[test]
    fn parses_contextual_approval_and_cancellation_commands() {
        assert_eq!(
            parse_voice_command("Yes, go ahead", true),
            Some(VoiceCommand::ApprovePending)
        );
        assert_eq!(
            parse_voice_command("No", true),
            Some(VoiceCommand::DenyPending)
        );
        assert_eq!(
            parse_voice_command("Cancel task", false),
            Some(VoiceCommand::CancelActiveTasks)
        );
        // Outside approval context, "no" is a dismiss phrase
        assert_eq!(
            parse_voice_command("No, thanks!", false),
            Some(VoiceCommand::Dismiss)
        );
        assert!(is_voice_dismiss_phrase("  That's all. "));
    }

    #[test]
    fn parses_direct_action_and_utility_voice_commands() {
        assert_eq!(
            parse_voice_command("Open Firefox!", false),
            Some(VoiceCommand::SupervisorTask {
                instruction: "Launch Firefox using app.launch.".to_owned(),
                acknowledgement: "Opening Firefox.".to_owned(),
            })
        );
        assert_eq!(
            parse_voice_command("Go to github dot com", false),
            Some(VoiceCommand::SupervisorTask {
                instruction: "Navigate to https://github.com in Firefox using browser.navigate."
                    .to_owned(),
                acknowledgement: "Opening github dot com.".to_owned(),
            })
        );
        assert_eq!(
            parse_voice_command("Search for latest Chelsea news", false),
            Some(VoiceCommand::SupervisorTask {
                instruction: "Search the web for \"latest Chelsea news\" using web.search and provide a concise spoken-friendly summary of the results."
                    .to_owned(),
                acknowledgement: "Searching for latest Chelsea news.".to_owned(),
            })
        );
        assert_eq!(
            parse_voice_command("Search memory for deployment", false),
            Some(VoiceCommand::MemorySearch {
                query: "deployment".to_owned(),
            })
        );
        assert_eq!(
            parse_voice_command("What are you doing?", false),
            Some(VoiceCommand::CheckStatus)
        );
        assert_eq!(
            parse_voice_command("Mute microphone", false),
            Some(VoiceCommand::MuteMic)
        );
        assert_eq!(
            parse_voice_command("Repeat that", false),
            Some(VoiceCommand::RepeatLastReply)
        );
        assert_eq!(
            parse_voice_command("What can you do?", false),
            Some(VoiceCommand::VoiceHelp)
        );
    }

    #[test]
    fn falls_back_to_supervisor_task_for_general_requests() {
        assert_eq!(
            parse_voice_command("Summarize Cargo.toml for me", false),
            Some(VoiceCommand::SupervisorTask {
                instruction: "Summarize Cargo.toml for me".to_owned(),
                acknowledgement: "On it.".to_owned(),
            })
        );
    }
}
