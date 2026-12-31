use anyhow::{Context, Result};
use clap::Parser;
use serde::Serialize;
use std::{
    io::{self, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    agent::{
        audit::{append_audit_entries, AuditDecision},
        eval::run_evaluation_suite,
        loop_engine::{
            run_agent_loop, ToolExecutionOutput, ToolExecutor, ToolPolicyGate, UserClarifier,
        },
        queue::{LocalDurableQueue, TaskEnvelope},
        state::LoopBudget,
        supervisor::run_supervised_task,
        surfaces::{
            fetch_readonly_url, move_workspace_file, platform_compatibility_matrix, run_os_command,
            web_search,
        },
        validator::{RiskLevel, ValidatedToolCall},
        verifier::RuntimeTaskVerifier,
        worker::{SubAgentRuntime, SubAgentRuntimeFactory},
    },
    config::{
        Cli, Command, DraftsCommand, HistoryCommand, LearningCommand, McpCommand, MemoryCommand,
        OrchestratorConfig, PolicyCommand, ResolvedModelConfig, ServiceCommand, Settings,
        SkillsV2Command, VoiceCommand,
    },
    desktop::{
        self, DesktopAdapter, LaunchTarget, PlatformDesktopAdapter, SemanticEvent, SnapshotRegistry,
    },
    history::{self, SkillRunOutcome},
    learning,
    mcp,
    memory::{self, MemoryKind},
    model::{
        build_model_provider, provider::BoxFuture, EgressClass, EgressPolicy,
        GeminiInteractionsProvider, ModelClient,
    },
    planning::Plan,
    policy::{
        missing_required_input,
        tool_config::{self, ToolApprovalMode, ToolId},
        validate_plan_for_task,
    },
    service::{
        client::IpcClient,
        protocol::{default_socket_path, default_token_path, IpcRequestKind},
        server::{serve_uds, ServiceConfig},
        ui_bridge::serve_ui_bridge,
    },
    skills::{
        self, catalog,
        v2::{
            authoring::{
                default_drafts_dir, default_user_skills_dir, draft_skill_from_report,
                list_skill_drafts_at, promote_skill_draft_at, save_skill_draft_at,
            },
            check_skill_capabilities, discover_skill_packages, load_skill_body, load_skill_package,
            read_skill_reference, resolve_skill_recipe_path, retrieve_skills_v2, SkillV2Package,
        },
    },
    trace::{ExecutionTrace, LifecycleStage, StageStatus},
    voice,
};

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    let tracing_mode = match &cli.command {
        Command::Ui { .. }
        | Command::Service {
            action: ServiceCommand::Serve,
        } => crate::observability::TracingMode::Daemon,
        _ => crate::observability::TracingMode::Cli,
    };
    crate::observability::init_tracing(tracing_mode);
    match cli.command {
        Command::CheckModel => {
            let resolved = ResolvedModelConfig::resolve(
                cli.provider,
                &cli.llama_url,
                &cli.model,
                &cli.gemini_base_url,
                &cli.gemini_model,
            )?;
            match resolved {
                ResolvedModelConfig::Gemini(gemini) => {
                    let provider = GeminiInteractionsProvider::new(
                        gemini.clone(),
                        EgressPolicy::CloudOptIn {
                            allow_task_text: true,
                            allow_redacted_snapshots: true,
                            allow_screenshots: false,
                        },
                    )?;
                    provider.check_health().await?;
                    println!(
                        "Configured Gemini model '{}' is reachable (v1beta/interactions).",
                        gemini.model
                    );
                }
                ResolvedModelConfig::Local(settings) => {
                    let model_name = settings.model.clone();
                    let model = ModelClient::new(settings)?;
                    model.check_health().await?;
                    println!(
                        "Configured local model server ('{}') is reachable.",
                        model_name
                    );
                }
            }
        }
        Command::Skills => {
            println!("{}", serde_json::to_string_pretty(&catalog())?);
        }
        Command::Apps => {
            println!(
                "{}",
                serde_json::to_string_pretty(&desktop::discover_applications())?
            );
        }
        Command::Platform => {
            println!(
                "{}",
                serde_json::to_string_pretty(&platform_compatibility_matrix())?
            );
        }
        Command::ValidateSkill { path } => {
            let (id, version, step_count) = skills::validate_manifest_file(&path)?;
            println!(
                "Valid Version 1 skill manifest {}@{} ({} step(s)). Validation only; it was not installed or executed.",
                id,
                version,
                step_count
            );
        }
        Command::InstallSkill { path } => {
            let skill = skills::install_skill(&path)?;
            println!(
                "Installed immutable skill {}@{} ({}).",
                skill.id,
                skill.version,
                if skill.active { "active" } else { "inactive" }
            );
        }
        Command::ActivateSkill { id, version } => {
            let skill = skills::activate_skill_version(&id, &version)?;
            println!(
                "Activated navigation skill {}@{} for task matching.",
                skill.id, skill.version
            );
        }
        Command::RollbackSkill { id } => {
            let skill = skills::rollback_skill_version(&id)?;
            println!(
                "Rolled back navigation skill {} to version {}.",
                skill.id, skill.version
            );
        }
        Command::ListInstalledSkills => {
            println!(
                "{}",
                serde_json::to_string_pretty(&skills::list_installed_skills()?)?
            );
        }
        Command::RetrieveSkills { task } => {
            if task.trim().is_empty() {
                anyhow::bail!("Task must not be empty");
            }
            let docs = skills::load_active_skill_documents()?;
            let model = Settings::from_values(&cli.llama_url, &cli.model)
                .ok()
                .and_then(|s| ModelClient::new(s).ok());
            let retrieved = skills::retrieve_skills(&task, &docs, model.as_ref(), 3).await;
            let summaries: Vec<_> = retrieved.iter().map(|s| s.summary()).collect();
            println!("{}", serde_json::to_string_pretty(&summaries)?);
        }
        Command::Policy { action } => match action {
            PolicyCommand::Status => {
                for (tool, mode) in tool_config::status()? {
                    println!("{:<20} {}", tool.as_str(), mode.as_str());
                }
            }
            PolicyCommand::Set { tool, mode } => {
                if mode == ToolApprovalMode::Auto && !confirm_auto_policy(tool)? {
                    println!("Policy update cancelled.");
                } else {
                    tool_config::set_mode(tool, mode)?;
                    println!(
                        "Updated tool '{}' policy to '{}'.",
                        tool.as_str(),
                        mode.as_str()
                    );
                }
            }
            PolicyCommand::Reset => {
                tool_config::reset()?;
                println!("Reset all tool policies to safe defaults.");
            }
        },
        Command::Voice { action } => match action {
            VoiceCommand::Status => {
                println!("{}", serde_json::to_string_pretty(&voice::status()?)?);
            }
            VoiceCommand::EnableStt => {
                if confirm_voice_stt()? {
                    let cfg = voice::set_stt_enabled(true)?;
                    println!("{}", serde_json::to_string_pretty(&cfg)?);
                } else {
                    println!("Voice-to-text (STT) activation cancelled.");
                }
            }
            VoiceCommand::DisableStt => {
                let cfg = voice::set_stt_enabled(false)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::EnableTts => {
                let cfg = voice::set_tts_enabled(true)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::DisableTts => {
                let cfg = voice::set_tts_enabled(false)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::EnableWake => {
                let cfg = voice::set_wake_enabled(true)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::DisableWake => {
                let cfg = voice::set_wake_enabled(false)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::SetWakePhrase { phrase } => {
                let cfg = voice::set_wake_phrase(&phrase)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::Mute => {
                let cfg = voice::set_muted(true)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::Unmute => {
                let cfg = voice::set_muted(false)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            VoiceCommand::Capabilities => {
                let caps = voice::pipeline::detect_voice_capabilities();
                println!("{}", serde_json::to_string_pretty(&caps)?);
            }
            VoiceCommand::Speak {
                text,
                output,
                gateway_only,
            } => {
                let cfg = voice::status()?;
                if !cfg.tts_enabled {
                    anyhow::bail!(
                        "Text-to-voice is disabled. Enable it with `forgeos voice enable-tts`."
                    );
                }
                let settings = Settings::from_values(&cli.llama_url, &cli.model)?;
                let gw_tts = voice::pipeline::GatewayTtsAdapter::new(
                    settings.base_url,
                    settings.api_key,
                    output.clone(),
                )?;
                let out = match voice::pipeline::TextToSpeech::synthesize(&gw_tts, &text).await {
                    Ok(out) => out,
                    Err(gw_err) if !gateway_only && output.is_none() => {
                        eprintln!(
                            "Gateway TTS unavailable ({gw_err}); falling back to local TTS."
                        );
                        let local = voice::pipeline::LocalSystemTts;
                        voice::pipeline::TextToSpeech::synthesize(&local, &text).await?
                    }
                    Err(gw_err) => return Err(gw_err),
                };
                println!(
                    "Spoke {} character(s) via '{}'.",
                    out.spoken_chars, out.backend
                );
            }
            VoiceCommand::Transcribe { path, language } => {
                let cfg = voice::status()?;
                if !cfg.stt_enabled {
                    anyhow::bail!(
                        "Speech-to-text is disabled. Enable it with `forgeos voice enable-stt`."
                    );
                }
                let settings = Settings::from_values(&cli.llama_url, &cli.model)?;
                let audio = voice::pipeline::GatewaySttAdapter::load_wav_file(&path)?;
                let stt = voice::pipeline::GatewaySttAdapter::new(
                    settings.base_url,
                    settings.api_key,
                    language,
                )?;
                let transcript = voice::pipeline::SpeechToText::transcribe(&stt, audio).await?;
                println!("{}", serde_json::to_string_pretty(&transcript)?);
            }
        },
        Command::Mcp { action } => match action {
            McpCommand::List => {
                println!("{}", serde_json::to_string_pretty(&mcp::list_servers()?)?);
            }
            McpCommand::AddStdio {
                name,
                command,
                args,
            } => {
                let entry = mcp::add_stdio_server(&name, &command, args)?;
                println!("{}", serde_json::to_string_pretty(&entry)?);
            }
            McpCommand::AddHttp { name, url } => {
                let entry = mcp::add_http_server(&name, &url)?;
                println!("{}", serde_json::to_string_pretty(&entry)?);
            }
            McpCommand::Remove { name } => {
                if mcp::remove_server(&name)? {
                    println!("Removed MCP server '{name}'.");
                } else {
                    println!("No MCP server named '{name}' was registered.");
                }
            }
            McpCommand::Tools { name } => {
                let server = mcp::get_server(&name)?;
                let tools = mcp::list_tools(&server).await?;
                println!("{}", serde_json::to_string_pretty(&tools)?);
            }
            McpCommand::Call { server, tool, args } => {
                let mut trace = ExecutionTrace::new();
                let server_cfg = mcp::get_server(&server)?;
                let parsed_args: serde_json::Value =
                    serde_json::from_str(&args).context("MCP --args must be valid JSON")?;
                trace.record(
                    LifecycleStage::Accept,
                    StageStatus::Ok,
                    format!("Prepared MCP call {server}.{tool}"),
                );
                let summary = format!("Call external MCP tool '{tool}' on server '{server}'");
                if tool_config::authorize_tool(ToolId::McpCall, &summary, || {
                    confirm_mcp_call(&server, &tool, &parsed_args)
                })? {
                    trace.record(
                        LifecycleStage::Authorize,
                        StageStatus::Ok,
                        format!("Authorized MCP call {server}.{tool}"),
                    );
                    let result = mcp::call_tool(&server_cfg, &tool, parsed_args).await?;
                    trace.record(
                        LifecycleStage::Execute,
                        StageStatus::Ok,
                        format!("Received response from MCP server '{server}'"),
                    );
                    trace.record(
                        LifecycleStage::Report,
                        StageStatus::Ok,
                        "Returned untrusted external MCP response",
                    );
                    trace.print_summary();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "server": server,
                            "tool": tool,
                            "trust": "untrusted_external_data",
                            "result": result
                        }))?
                    );
                } else {
                    trace.record(
                        LifecycleStage::Authorize,
                        StageStatus::Denied,
                        "MCP call cancelled by user",
                    );
                    trace.print_summary();
                    println!("MCP call cancelled.");
                }
            }
        },
        Command::RunSkill { path, url } => {
            run_manifest_skill(&path, url.as_deref(), None).await?;
        }
        Command::RunInstalledSkill { id, version, url } => {
            let path = skills::resolve_installed_skill(&id, &version)?;
            run_manifest_skill(&path, url.as_deref(), Some((&id, &version))).await?;
        }
        Command::RunTask { task, url } => {
            let docs = skills::load_active_skill_documents()?;
            let model = Settings::from_values(&cli.llama_url, &cli.model)
                .ok()
                .and_then(|s| ModelClient::new(s).ok());
            let retrieved = skills::retrieve_skills(&task, &docs, model.as_ref(), 3).await;
            if let Some(best) = retrieved.first() {
                eprintln!(
                    "Retrieved skill {}@{} (score: {:.2}).",
                    best.manifest.id, best.manifest.version, best.score
                );
                run_manifest_skill(
                    &best.path,
                    Some(&url),
                    Some((&best.manifest.id, &best.manifest.version)),
                )
                .await?;
            } else {
                anyhow::bail!(
                    "No active installed skill matched this task. Install a relevant skill with `install-skill` or teach one with `teach`."
                );
            }
        }
        Command::History { action } => match action {
            HistoryCommand::Status => {
                let (enabled, entries, retention_days) = history::status()?;
                println!(
                    "Skill-run history is {}; {entries} record(s) stored.",
                    if enabled { "enabled" } else { "disabled" }
                );
                println!(
                    "Retention: at most 100 entries{}.",
                    match retention_days {
                        Some(days) => format!(", pruned after {days} day(s)"),
                        None => String::new(),
                    }
                );
                println!("Only run source, optional skill ID/version, timestamp, and outcome are stored.");
            }
            HistoryCommand::List => {
                println!("{}", serde_json::to_string_pretty(&history::entries()?)?);
            }
            HistoryCommand::Enable => {
                history::set_enabled(true)?;
                println!("Navigation history enabled. Only run source, optional skill ID/version, timestamp, and outcome are stored; task text, URLs, and UI content are excluded. At most 100 entries are kept.");
            }
            HistoryCommand::Disable => {
                history::set_enabled(false)?;
                println!(
                    "Navigation history disabled. Existing entries are retained until cleared."
                );
            }
            HistoryCommand::Clear => {
                if confirm_history_clear()? {
                    let removed = history::clear()?;
                    println!("Deleted {removed} navigation-history record(s).");
                } else {
                    println!("History clear cancelled.");
                }
            }
            HistoryCommand::Retention { days } => {
                let parsed =
                    if days.trim().eq_ignore_ascii_case("none") {
                        None
                    } else {
                        Some(days.trim().parse::<u32>().context(
                            "Retention must be a positive integer number of days or 'none'",
                        )?)
                    };
                history::set_retention_days(parsed)?;
                match parsed {
                    Some(d) => println!("Set history retention to {d} day(s)."),
                    None => println!(
                        "Disabled age-based history pruning (100-entry cap still applies)."
                    ),
                }
            }
        },
        Command::Launch { application } => {
            let mut trace = ExecutionTrace::new();
            trace.record(
                LifecycleStage::Accept,
                StageStatus::Ok,
                format!("Launch request for {}", application.display_name()),
            );
            let summary = format!("Launch {}", application.display_name());
            if tool_config::authorize_tool(ToolId::AppLaunch, &summary, || {
                confirm_launch(application)
            })? {
                trace.record(
                    LifecycleStage::Authorize,
                    StageStatus::Ok,
                    "Application launch authorized",
                );
                let adapter = PlatformDesktopAdapter;
                let pid = adapter.launch(application)?;
                trace.record(
                    LifecycleStage::Execute,
                    StageStatus::Ok,
                    format!("Spawned {} (PID {pid})", application.display_name()),
                );
                let verify_summary = format!(
                    "Verify {} active window readiness",
                    application.display_name()
                );
                let verify_authorized =
                    tool_config::authorize_tool(ToolId::UiObserve, &verify_summary, || {
                        confirm_launch_readiness(application)
                    })
                    .unwrap_or(false);
                if verify_authorized {
                    match desktop::wait_for_active_window(
                        application,
                        std::time::Duration::from_secs(5),
                    )
                    .await
                    {
                        Ok(true) => {
                            trace.record(
                                LifecycleStage::Verify,
                                StageStatus::Ok,
                                "Active window verified",
                            );
                            println!(
                                "Started {} launcher process (PID {pid}); active window verified.",
                                application.display_name()
                            );
                        }
                        Ok(false) => {
                            trace.record(
                                LifecycleStage::Verify,
                                StageStatus::Failed,
                                "Active window not detected within 5s",
                            );
                            println!(
                                "Started {} launcher process (PID {pid}); active window was not detected within 5s.",
                                application.display_name()
                            );
                        }
                        Err(err) => {
                            trace.record(
                                LifecycleStage::Verify,
                                StageStatus::Failed,
                                format!("Readiness check failed: {err:#}"),
                            );
                            println!(
                                "Started {} launcher process (PID {pid}); readiness check failed: {err:#}",
                                application.display_name()
                            );
                        }
                    }
                } else {
                    trace.record(
                        LifecycleStage::Verify,
                        StageStatus::Skipped,
                        "Application readiness verification skipped or declined",
                    );
                    println!(
                        "Started {} launcher process (PID {pid}). Application readiness is not verified.",
                        application.display_name()
                    );
                }
                trace.record(LifecycleStage::Report, StageStatus::Ok, "Launch reported");
                trace.print_summary();
            } else {
                trace.record(
                    LifecycleStage::Authorize,
                    StageStatus::Denied,
                    "Launch cancelled by user",
                );
                trace.print_summary();
                println!("Launch cancelled.");
            }
        }
        Command::Navigate { url } => {
            let mut trace = ExecutionTrace::new();
            let url = desktop::normalize_navigation_url(&url)?;
            trace.record(
                LifecycleStage::Accept,
                StageStatus::Ok,
                "Normalized HTTP(S) navigation request",
            );
            let summary = format!("Open {url} in Firefox");
            if tool_config::authorize_tool(ToolId::BrowserNavigate, &summary, || {
                confirm_navigation(&url)
            })? {
                trace.record(
                    LifecycleStage::Authorize,
                    StageStatus::Ok,
                    "Navigation authorized",
                );
                record_execution_result(
                    execute_navigation(&url, &mut trace).await,
                    history::record_direct_navigation,
                    "Navigation completed, but local history could not be updated",
                    "Could not record the failed navigation in local history",
                )?;
                trace.record(
                    LifecycleStage::Report,
                    StageStatus::Ok,
                    "Direct navigation reported",
                );
                trace.print_summary();
            } else {
                trace.record(
                    LifecycleStage::Authorize,
                    StageStatus::Denied,
                    "Navigation cancelled by user",
                );
                trace.print_summary();
                history::record_direct_navigation(SkillRunOutcome::Cancelled)?;
                println!("Navigation cancelled.");
            }
        }
        Command::Observe { application } => {
            let summary = format!("Observe {} accessibility tree", application.display_name());
            if tool_config::authorize_tool(ToolId::UiObserve, &summary, || {
                confirm_observation(application)
            })? {
                let observation = desktop::observe(application).await?;
                println!("{}", serde_json::to_string_pretty(&observation)?);
            } else {
                println!("Observation cancelled.");
            }
        }
        Command::Teach { application } => {
            let summary = format!("Record teaching trace in {}", application.display_name());
            if tool_config::authorize_tool(ToolId::UiObserve, &summary, || {
                confirm_teaching(application)
            })? {
                if let Some(events) = desktop::record_teaching(application).await? {
                    if events.is_empty() {
                        println!("No supported semantic events were captured; nothing was saved.");
                    } else {
                        review_and_save_teaching_trace(application, events)?;
                    }
                }
            } else {
                println!("Teaching cancelled.");
            }
        }
        Command::Drafts { action } => match action {
            DraftsCommand::List => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&skills::list_teaching_drafts()?)?
                );
            }
            DraftsCommand::Show { filename } => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&skills::read_teaching_draft(&filename)?)?
                );
            }
            DraftsCommand::Delete { filename } => {
                if confirm_draft_delete(&filename)? {
                    skills::delete_teaching_draft(&filename)?;
                    println!("Deleted teaching draft '{filename}'.");
                } else {
                    println!("Draft deletion cancelled.");
                }
            }
        },
        Command::Plan { task } => {
            if task.trim().is_empty() {
                anyhow::bail!("Task must not be empty");
            }
            let mut trace = ExecutionTrace::new();
            trace.record(
                LifecycleStage::Accept,
                StageStatus::Ok,
                "Accepted planning task",
            );
            let docs = skills::load_active_skill_documents()?;
            let resolved = ResolvedModelConfig::resolve(
                cli.provider,
                &cli.llama_url,
                &cli.model,
                &cli.gemini_base_url,
                &cli.gemini_model,
            )?;
            let local_client = match &resolved {
                ResolvedModelConfig::Local(settings) => Some(ModelClient::new(settings.clone())?),
                ResolvedModelConfig::Gemini(_) => None,
            };
            let retrieved = skills::retrieve_skills(&task, &docs, local_client.as_ref(), 3).await;
            if !retrieved.is_empty() {
                let labels: Vec<_> = retrieved
                    .iter()
                    .map(|s| {
                        format!(
                            "{}@{}(score={:.2})",
                            s.manifest.id, s.manifest.version, s.score
                        )
                    })
                    .collect();
                trace.record(
                    LifecycleStage::RetrieveSkills,
                    StageStatus::Ok,
                    format!(
                        "Retrieved {} skill(s): {}",
                        retrieved.len(),
                        labels.join(", ")
                    ),
                );
                eprintln!("Retrieved skills: {}", labels.join(", "));
            } else {
                trace.record(
                    LifecycleStage::RetrieveSkills,
                    StageStatus::Skipped,
                    "No matching active skills found",
                );
                eprintln!(
                    "No active installed skills matched this task; planning with base rules only."
                );
            }
            let matched_ids: Vec<String> = retrieved
                .iter()
                .map(|s| format!("{}@{}", s.manifest.id, s.manifest.version))
                .collect();
            let plan = if let Some(question) = missing_required_input(&task) {
                trace.record(
                    LifecycleStage::Plan,
                    StageStatus::Ok,
                    "Requested clarification for missing required input",
                );
                Plan::needs_clarification(question)
            } else {
                let proposal = match &resolved {
                    ResolvedModelConfig::Gemini(gemini) => {
                        let provider = GeminiInteractionsProvider::new(
                            gemini.clone(),
                            EgressPolicy::CloudOptIn {
                                allow_task_text: true,
                                allow_redacted_snapshots: true,
                                allow_screenshots: false,
                            },
                        )?;
                        provider.plan(&task, &retrieved).await?
                    }
                    ResolvedModelConfig::Local(_) => {
                        local_client
                            .as_ref()
                            .expect("local_client initialized for local provider")
                            .plan(&task, &retrieved)
                            .await?
                    }
                };
                validate_plan_for_task(&task, &proposal)?;
                trace.record(
                    LifecycleStage::Plan,
                    StageStatus::Ok,
                    "Generated and policy-validated structured plan",
                );
                Plan::from_response(proposal, matched_ids)
            };
            trace.record(
                LifecycleStage::Authorize,
                StageStatus::Skipped,
                "Planning-only mode; no actions authorized",
            );
            trace.record(LifecycleStage::Report, StageStatus::Ok, "Plan returned");
            println!(
                "{}",
                serde_json::to_string_pretty(&PlanOutput {
                    execution: "not_executed",
                    notice: "Planning only. ForgeOS did not interact with desktop applications.",
                    plan,
                    trace,
                })?
            );
        }
        Command::Learning { action } => match action {
            LearningCommand::Status => {
                let cfg = learning::status()?;
                let queued = learning::preview_queue()?.len();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "enabled": cfg.enabled,
                        "endpoint": cfg.endpoint,
                        "pending_uploads": queued,
                    }))?
                );
            }
            LearningCommand::Enable => {
                let cfg = learning::set_enabled(true)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            LearningCommand::Disable => {
                let cfg = learning::set_enabled(false)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            LearningCommand::PreviewQueue => {
                let records = learning::preview_queue()?;
                println!("{}", serde_json::to_string_pretty(&records)?);
            }
            LearningCommand::ClearQueue => {
                let cleared = learning::clear_queue()?;
                println!("Cleared {cleared} pending contribution record(s).");
            }
            LearningCommand::VerifyRelease {
                path,
                publisher_key,
            } => {
                let release = learning::signed_skill::load_release_file(&path)?;
                let mut trusted = std::collections::BTreeMap::new();
                trusted.insert(release.publisher_id.clone(), publisher_key);
                let policy = tool_config::status()?;
                learning::signed_skill::verify_release(
                    &release,
                    &trusted,
                    &[],
                    std::env::consts::OS,
                    &policy,
                )?;
                println!(
                    "Verified signed release {}@{} (channel: {:?}, sha256: {}).",
                    release.skill_name,
                    release.version,
                    release.channel,
                    release.content_sha256
                );
            }
            LearningCommand::InstallRelease {
                path,
                publisher_key,
            } => {
                let release = learning::signed_skill::load_release_file(&path)?;
                let mut trusted = std::collections::BTreeMap::new();
                trusted.insert(release.publisher_id.clone(), publisher_key);
                let policy = tool_config::status()?;
                learning::signed_skill::verify_release(
                    &release,
                    &trusted,
                    &[],
                    std::env::consts::OS,
                    &policy,
                )?;
                let installed = learning::signed_skill::install_verified_release_at(
                    &default_user_skills_dir()?,
                    &release,
                )?;
                println!(
                    "Installed verified release {}@{} (prior version archived for offline rollback).",
                    installed.metadata.name, installed.metadata.version
                );
            }
            LearningCommand::RollbackV2 { name } => {
                let restored = learning::signed_skill::rollback_v2_skill_at(
                    &default_user_skills_dir()?,
                    &name,
                )?;
                println!(
                    "Rolled back skill {} to version {} (offline).",
                    restored.metadata.name, restored.metadata.version
                );
            }
        },
        Command::Memory { action } => match action {
            MemoryCommand::List { kind } => {
                let records = memory::list_records(kind)?;
                println!("{}", serde_json::to_string_pretty(&records)?);
            }
            MemoryCommand::Search { query, limit } => {
                let records = memory::search_records(&query, limit)?;
                println!("{}", serde_json::to_string_pretty(&records)?);
            }
            MemoryCommand::Show { id } => match memory::get_record(&id)? {
                Some(rec) => println!("{}", serde_json::to_string_pretty(&rec)?),
                None => anyhow::bail!("No memory record found with id '{id}'"),
            },
            MemoryCommand::Add {
                content,
                kind,
                scope,
                retention_days,
            } => {
                let rec = memory::add_record(
                    kind,
                    &scope,
                    "user_cli",
                    &content,
                    retention_days,
                    None,
                )?;
                println!("{}", serde_json::to_string_pretty(&rec)?);
            }
            MemoryCommand::Forget { id } => {
                if memory::forget_record(&id)? {
                    println!("Deleted memory record '{id}'.");
                } else {
                    anyhow::bail!("No memory record found with id '{id}'");
                }
            }
            MemoryCommand::Stats => {
                println!("{}", serde_json::to_string_pretty(&memory::stats()?)?);
            }
        },
        Command::Eval => {
            let report = run_evaluation_suite().await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.all_passed() {
                anyhow::bail!("Evaluation suite reported failures or safety regressions");
            }
        }
        Command::Ui { host, port } => {
            serve_ui_bridge(&host, port, std::path::PathBuf::from("apps/forge-ui/dist")).await?;
        }
        Command::Service { action } => match action {
            ServiceCommand::Serve => {
                let config = ServiceConfig {
                    socket_path: default_socket_path()?,
                    token_path: default_token_path()?,
                    provider: cli.provider,
                    llama_url: cli.llama_url,
                    model: cli.model,
                    gemini_base_url: cli.gemini_base_url,
                    gemini_model: cli.gemini_model,
                };
                serve_uds(config, Arc::new(AtomicBool::new(false))).await?;
            }
            ServiceCommand::Health => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(IpcRequestKind::Health, serde_json::json!({}))?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "IPC health failed".into()));
                }
            }
            ServiceCommand::Submit {
                task,
                max_steps,
                max_seconds,
                max_tokens,
                cloud_opt_in,
            } => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(
                    IpcRequestKind::TaskSubmit,
                    serde_json::json!({
                        "task": task,
                        "max_steps": max_steps,
                        "max_seconds": max_seconds,
                        "max_tokens": max_tokens,
                        "cloud_opt_in": cloud_opt_in,
                    }),
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "Task submit failed".into()));
                }
            }
            ServiceCommand::Status { task_id } => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(
                    IpcRequestKind::TaskStatus,
                    serde_json::json!({ "task_id": task_id }),
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "Task status failed".into()));
                }
            }
            ServiceCommand::Approve { task_id, decision } => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(
                    IpcRequestKind::TaskApprove,
                    serde_json::json!({ "task_id": task_id, "decision": decision }),
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "Task approve failed".into()));
                }
            }
            ServiceCommand::Cancel { task_id } => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(
                    IpcRequestKind::TaskCancel,
                    serde_json::json!({ "task_id": task_id }),
                )?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "Task cancel failed".into()));
                }
            }
            ServiceCommand::Stop => {
                let client = IpcClient::connect_default()?;
                let resp = client.send(IpcRequestKind::ServiceShutdown, serde_json::json!({}))?;
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if !resp.ok {
                    anyhow::bail!(resp.error.unwrap_or_else(|| "Service stop failed".into()));
                }
            }
        },
        Command::SkillsV2 { action } => match action {
            SkillsV2Command::List => {
                let policy = tool_config::status()?;
                let packages = discover_skill_packages()?;
                let rows: Vec<_> = packages
                    .iter()
                    .map(|pkg| {
                        let check = check_skill_capabilities(&pkg.metadata, &policy);
                        serde_json::json!({
                            "name": pkg.metadata.name,
                            "version": pkg.metadata.version,
                            "risk_level": pkg.metadata.risk_level,
                            "description": pkg.metadata.description,
                            "capabilities": pkg.metadata.capabilities,
                            "references": pkg.available_references,
                            "recipes": pkg.available_recipes,
                            "policy_status": check,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            }
            SkillsV2Command::Show { name } => {
                let policy = tool_config::status()?;
                let packages = discover_skill_packages()?;
                let pkg = packages
                    .into_iter()
                    .find(|p| p.metadata.name == name)
                    .with_context(|| format!("No v2 skill named '{name}' was found"))?;
                let check = check_skill_capabilities(&pkg.metadata, &policy);
                let body = load_skill_body(&pkg)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "metadata": pkg.metadata,
                        "policy_status": check,
                        "references": pkg.available_references,
                        "recipes": pkg.available_recipes,
                        "body": body.markdown,
                    }))?
                );
            }
            SkillsV2Command::Validate { path } => {
                let pkg = load_skill_package(&path)?;
                for recipe in &pkg.available_recipes {
                    let recipe_path = resolve_skill_recipe_path(&pkg, recipe)?;
                    skills::validate_manifest_file(&recipe_path)?;
                }
                println!(
                    "Valid Skill v2 package {}@{} ({} reference(s), {} recipe(s)).",
                    pkg.metadata.name,
                    pkg.metadata.version,
                    pkg.available_references.len(),
                    pkg.available_recipes.len()
                );
            }
            SkillsV2Command::Retrieve { task } => {
                if task.trim().is_empty() {
                    anyhow::bail!("Task must not be empty");
                }
                let policy = tool_config::status()?;
                let packages = discover_skill_packages()?;
                let model = Settings::from_values(&cli.llama_url, &cli.model)
                    .ok()
                    .and_then(|s| ModelClient::new(s).ok());
                let retrieved =
                    retrieve_skills_v2(&task, &packages, model.as_ref(), &policy, 3).await;
                let summaries: Vec<_> = retrieved.iter().map(|s| s.summary()).collect();
                println!("{}", serde_json::to_string_pretty(&summaries)?);
            }
            SkillsV2Command::DraftList => {
                let drafts = list_skill_drafts_at(&default_drafts_dir()?)?;
                let rows: Vec<_> = drafts
                    .iter()
                    .map(|p| {
                        serde_json::json!({
                            "name": p.metadata.name,
                            "version": p.metadata.version,
                            "description": p.metadata.description,
                            "capabilities": p.metadata.capabilities,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            }
            SkillsV2Command::Promote { name } => {
                let eval = run_evaluation_suite().await?;
                if !eval.all_passed() {
                    anyhow::bail!(
                        "Refusing to promote draft '{name}': evaluation suite did not pass"
                    );
                }
                let promoted =
                    promote_skill_draft_at(&default_drafts_dir()?, &default_user_skills_dir()?, &name)?;
                println!(
                    "Promoted skill {}@{} to local active library (previous version archived if present).",
                    promoted.metadata.name, promoted.metadata.version
                );
            }
        },
        Command::Agent {
            task,
            max_steps,
            max_seconds,
            max_tokens,
            cloud_opt_in,
            save_draft,
        } => {
            if task.trim().is_empty() {
                anyhow::bail!("Task must not be empty");
            }
            let resolved = ResolvedModelConfig::resolve(
                cli.provider,
                &cli.llama_url,
                &cli.model,
                &cli.gemini_base_url,
                &cli.gemini_model,
            )?;
            let orch_cfg = OrchestratorConfig::from_env();
            let supervisor_resolved =
                resolved.with_model_override(orch_cfg.supervisor_model_override.as_deref());
            let subagent_resolved =
                resolved.with_model_override(orch_cfg.subagent_model_override.as_deref());
            let provider = build_model_provider(&supervisor_resolved, cloud_opt_in)?;

            let policy = tool_config::status()?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let cancel_flag = Arc::clone(&cancelled);
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    cancel_flag.store(true, Ordering::Relaxed);
                }
            });

            let task_id = format!(
                "task-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            );
            let budget = LoopBudget {
                max_steps: max_steps.max(1),
                max_wall_clock: Duration::from_secs(max_seconds.max(1)),
                max_total_tokens: max_tokens.max(1),
                max_invalid_tool_calls: 3,
                max_replans: 2,
                max_consecutive_errors: 2,
            };

            let allow_ui_observation = policy
                .iter()
                .find(|(id, _)| *id == ToolId::UiObserve)
                .map(|(_, mode)| *mode != ToolApprovalMode::Disabled)
                .unwrap_or(false);

            let report = if orch_cfg.enabled {
                let queue: Arc<dyn crate::agent::queue::TaskQueue> =
                    Arc::new(LocalDurableQueue::new_default());
                let factory: Arc<dyn SubAgentRuntimeFactory> = Arc::new(CliSubAgentFactory {
                    subagent_resolved,
                    cloud_opt_in,
                    allow_ui_observation,
                });
                let mut clarifier = CliUserClarifier;
                run_supervised_task(
                    task_id,
                    &task,
                    provider.as_ref(),
                    queue,
                    factory,
                    &mut clarifier,
                    budget,
                    orch_cfg.max_concurrency,
                    cancelled,
                    Box::new(|_| {}),
                )
                .await?
            } else {
                // Level 1 progressive disclosure: retrieve v2 skills by metadata only & check policy.
                let packages = discover_skill_packages().unwrap_or_default();
                let model_for_retrieval = match &resolved {
                    ResolvedModelConfig::Local(settings) => ModelClient::new(settings.clone()).ok(),
                    ResolvedModelConfig::Gemini(_) => None,
                };
                let retrieved_v2 = retrieve_skills_v2(
                    &task,
                    &packages,
                    model_for_retrieval.as_ref(),
                    &policy,
                    3,
                )
                .await;

                let mut selected_skills = Vec::new();
                let mut selected_packages = Vec::new();
                let mut loaded_bodies = Vec::new();
                for item in retrieved_v2 {
                    if item.capability_check.is_allowed() {
                        if let Ok(body) = load_skill_body(&item.package) {
                            selected_skills.push(format!(
                                "{}@{} (score={:.2})",
                                item.package.metadata.name,
                                item.package.metadata.version,
                                item.score
                            ));
                            selected_packages.push(item.package);
                            loaded_bodies.push(body);
                        }
                    } else {
                        eprintln!(
                            "Refused skill {}@{}: {:?}",
                            item.package.metadata.name,
                            item.package.metadata.version,
                            item.capability_check
                        );
                    }
                }

                let verifier = RuntimeTaskVerifier {
                    allow_ui_observation,
                };
                let mut clarifier = CliUserClarifier;
                let mut policy_gate = CliPolicyGate;
                let mut executor = CliToolExecutor::new(selected_packages);
                run_agent_loop(
                    task_id,
                    &task,
                    selected_skills,
                    &loaded_bodies,
                    provider.as_ref(),
                    &mut policy_gate,
                    &mut executor,
                    &verifier,
                    &mut clarifier,
                    budget,
                    cancelled,
                )
                .await?
            };

            if let Err(err) = append_audit_entries(&report.audit_entries) {
                eprintln!("Warning: could not persist audit entries: {err}");
            }
            // Record sanitized episodic memory (never stores raw task text or UI content).
            let episodic_summary = format!(
                "Agent run {} ended '{}' in {} step(s), {} replan(s), {} skill(s), {} verification check(s).",
                report.task_id,
                report.final_state.as_str(),
                report.steps_executed,
                report.replan_count,
                report.selected_skills.len(),
                report.verification_evidence.len(),
            );
            let _ = memory::add_record(
                MemoryKind::Episodic,
                "user",
                "agent_loop",
                &episodic_summary,
                Some(30),
                Some(report.task_id.clone()),
            );
            // Enqueue minimized experience record ONLY if user explicitly enabled cloud learning.
            let _ = learning::enqueue_record(learning::ExperienceRecord {
                schema_version: 1,
                event_id: report.task_id.clone(),
                skill_id: report
                    .selected_skills
                    .first()
                    .and_then(|s| s.split('@').next())
                    .unwrap_or("general")
                    .to_owned(),
                skill_version: "1.0.0".to_owned(),
                os_family: std::env::consts::OS.to_owned(),
                application_family: "desktop".to_owned(),
                outcome: report.final_state.as_str().to_owned(),
                verification_method: if report.verification_evidence.is_empty() {
                    "none".to_owned()
                } else {
                    "runtime_verifier".to_owned()
                },
                duration_ms: report.elapsed_ms,
                replan_count: report.replan_count,
            });
            if let Some(draft_name) = save_draft {
                match draft_skill_from_report(
                    &report,
                    &draft_name,
                    "Locally drafted skill from a verified ForgeOS agent run.",
                    "2026-12-24",
                )
                .and_then(|md| save_skill_draft_at(&default_drafts_dir()?, &draft_name, &md))
                {
                    Ok(dir) => eprintln!("Saved reviewable skill draft to {}", dir.display()),
                    Err(err) => eprintln!("Could not save skill draft '{draft_name}': {err}"),
                }
            }
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(())
}

struct CliSubAgentFactory {
    subagent_resolved: ResolvedModelConfig,
    cloud_opt_in: bool,
    allow_ui_observation: bool,
}

impl SubAgentRuntimeFactory for CliSubAgentFactory {
    fn build_runtime<'a>(
        &'a self,
        envelope: &'a TaskEnvelope,
        _cancelled: Arc<AtomicBool>,
    ) -> BoxFuture<'a, Result<SubAgentRuntime>> {
        Box::pin(async move {
            let provider = build_model_provider(&self.subagent_resolved, self.cloud_opt_in)?;
            let policy = tool_config::status().unwrap_or_default();
            let packages = discover_skill_packages().unwrap_or_default();
            let model_for_retrieval = match &self.subagent_resolved {
                ResolvedModelConfig::Local(settings) => ModelClient::new(settings.clone()).ok(),
                ResolvedModelConfig::Gemini(_) => None,
            };
            let retrieved_v2 = retrieve_skills_v2(
                &envelope.instruction,
                &packages,
                model_for_retrieval.as_ref(),
                &policy,
                3,
            )
            .await;

            let mut selected_skills = Vec::new();
            let mut selected_packages = Vec::new();
            let mut loaded_skill_bodies = Vec::new();
            for item in retrieved_v2 {
                if item.capability_check.is_allowed() {
                    if let Ok(body) = load_skill_body(&item.package) {
                        selected_skills.push(format!(
                            "{}@{} (score={:.2})",
                            item.package.metadata.name,
                            item.package.metadata.version,
                            item.score
                        ));
                        selected_packages.push(item.package);
                        loaded_skill_bodies.push(body);
                    }
                }
            }

            Ok(SubAgentRuntime {
                provider,
                policy_gate: Box::new(CliPolicyGate),
                executor: Box::new(CliToolExecutor::new(selected_packages)),
                verifier: Box::new(RuntimeTaskVerifier {
                    allow_ui_observation: self.allow_ui_observation,
                }),
                clarifier: Box::new(CliUserClarifier),
                selected_skills,
                loaded_skill_bodies,
            })
        })
    }
}

struct CliPolicyGate;

impl ToolPolicyGate for CliPolicyGate {
    fn authorize(&mut self, call: &ValidatedToolCall, risk: RiskLevel) -> Result<AuditDecision> {
        let Some(tool_id) = call.tool_id() else {
            return Ok(AuditDecision::Allowed);
        };
        let summary = call.sanitized_summary();
        let mode = tool_config::status()?
            .into_iter()
            .find(|(id, _)| *id == tool_id)
            .map(|(_, m)| m)
            .unwrap_or_else(|| tool_id.default_mode());

        match mode {
            ToolApprovalMode::Disabled => Ok(AuditDecision::DeniedByPolicy),
            ToolApprovalMode::Auto if risk != RiskLevel::High => {
                eprintln!("Auto-approved by tool policy ({}): {summary}", tool_id.as_str());
                Ok(AuditDecision::AutoApproved)
            }
            ToolApprovalMode::Ask | ToolApprovalMode::Auto => {
                eprint!(
                    "Approve action [risk={risk:?}] {summary}? [y/N/c(ancel)] "
                );
                io::stderr().flush()?;
                let mut response = String::new();
                io::stdin().read_line(&mut response)?;
                match response.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => Ok(AuditDecision::ApprovedByUser),
                    "c" | "cancel" => Ok(AuditDecision::Cancelled),
                    _ => Ok(AuditDecision::DeniedByUser),
                }
            }
        }
    }
}

struct CliToolExecutor {
    desktop: PlatformDesktopAdapter,
    selected_skills: Vec<SkillV2Package>,
    snapshots: SnapshotRegistry,
}

impl CliToolExecutor {
    fn new(selected_skills: Vec<SkillV2Package>) -> Self {
        Self {
            desktop: PlatformDesktopAdapter,
            selected_skills,
            snapshots: SnapshotRegistry::default(),
        }
    }
}

impl ToolExecutor for CliToolExecutor {
    fn execute<'a>(
        &'a mut self,
        call: &'a ValidatedToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionOutput>> {
        Box::pin(async move {
            match call {
                ValidatedToolCall::AppLaunch { application } => {
                    let pid = self.desktop.launch(*application)?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Launched {} (pid {pid}).",
                            application.display_name()
                        ),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::AppAttach { application } => {
                    let title = desktop::attach_app(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Attached to {} (active window title: {title}).",
                            application.display_name()
                        ),
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::UiSnapshot { application } => {
                    let snap_id = self.snapshots.allocate_snapshot_id();
                    let (snapshot, refs) =
                        desktop::snapshot_active_window(*application, snap_id).await?;
                    self.snapshots.register(*application, snap_id, refs);
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&snapshot)?,
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::UiClick {
                    application,
                    element_ref,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::click_element(*application, &entry).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Clicked {element_ref} ({}) in {}.",
                            entry.role,
                            application.display_name()
                        ),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiType {
                    application,
                    element_ref,
                    text,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::type_into_element(*application, &entry, text).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Entered {} byte(s) into {element_ref} in {} (readback verified).",
                            text.len(),
                            application.display_name()
                        ),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiKey { application, key } => {
                    desktop::press_key_chord(*application, key).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Sent key '{key}' to {}.", application.display_name()),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiScroll {
                    application,
                    direction,
                    amount,
                } => {
                    desktop::scroll_active_window(*application, *direction, *amount).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Scrolled {} {direction:?} by {amount}.",
                            application.display_name()
                        ),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiSelect {
                    application,
                    element_ref,
                    option,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::select_element_option(*application, &entry, option).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Selected option in {element_ref} for {}.",
                            application.display_name()
                        ),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiFocus {
                    application,
                    element_ref,
                } => {
                    let entry = self.snapshots.resolve(*application, element_ref)?.clone();
                    desktop::focus_element(*application, &entry).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Focused {element_ref} in {}.",
                            application.display_name()
                        ),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::UiScreenshot { application } => {
                    let cap = desktop::capture_target_window_screenshot(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&cap)?,
                        verified: true,
                        egress_class: Some(EgressClass::Screenshot),
                    })
                }
                ValidatedToolCall::UiObserve { application } => {
                    let obs = desktop::observe(*application).await?;
                    Ok(ToolExecutionOutput {
                        summary: serde_json::to_string(&obs)?,
                        verified: true,
                        egress_class: Some(EgressClass::RedactedSnapshot),
                    })
                }
                ValidatedToolCall::BrowserNavigate { url } => {
                    let pid = self.desktop.navigate(url)?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Opened Firefox for requested URL (pid {pid}); destination not yet verified."
                        ),
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WorkspaceRead { path } => {
                    let contents = std::fs::read_to_string(path)
                        .with_context(|| format!("Could not read workspace file '{path}'"))?;
                    Ok(ToolExecutionOutput {
                        summary: contents,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WorkspaceWrite { path, content } => {
                    let p = Path::new(path);
                    if p.exists() {
                        anyhow::bail!("Refusing to overwrite existing workspace file '{path}'");
                    }
                    std::fs::write(p, content)
                        .with_context(|| format!("Could not write workspace file '{path}'"))?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Created '{path}' ({} bytes).", content.len()),
                        verified: p.is_file(),
                        egress_class: None,
                    })
                }
                ValidatedToolCall::FsMove {
                    source,
                    destination,
                    dry_run,
                } => {
                    let msg = move_workspace_file(source, destination, *dry_run)?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: !*dry_run && Path::new(destination).is_file(),
                        egress_class: None,
                    })
                }
                ValidatedToolCall::ShellRun {
                    command,
                    working_dir,
                    timeout_secs,
                } => {
                    let out =
                        run_os_command(command, working_dir.as_deref(), *timeout_secs).await?;
                    Ok(ToolExecutionOutput {
                        summary: out,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::WebSearch { query, max_results } => {
                    let body = web_search(query, *max_results).await?;
                    Ok(ToolExecutionOutput {
                        summary: body,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::NetFetch { url } => {
                    let body = fetch_readonly_url(url).await?;
                    Ok(ToolExecutionOutput {
                        summary: body,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputTypeHuman { text, wpm } => {
                    let no_cancel = std::sync::atomic::AtomicBool::new(false);
                    let msg = desktop::input::type_human(text, *wpm, &no_cancel).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputKey { key } => {
                    let msg = desktop::input::press_system_key(key).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseMove { x, y, duration_ms } => {
                    let no_cancel = std::sync::atomic::AtomicBool::new(false);
                    let msg =
                        desktop::input::move_mouse_human(*x, *y, *duration_ms, &no_cancel).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseClick {
                    button,
                    double_click,
                    x,
                    y,
                } => {
                    let no_cancel = std::sync::atomic::AtomicBool::new(false);
                    let target = match (x, y) {
                        (Some(px), Some(py)) => Some((*px, *py)),
                        _ => None,
                    };
                    let msg = desktop::input::click_mouse_human(
                        *button,
                        *double_click,
                        target,
                        &no_cancel,
                    )
                    .await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::InputMouseScroll { direction, amount } => {
                    let msg = desktop::input::scroll_mouse_human(*direction, *amount).await?;
                    Ok(ToolExecutionOutput {
                        summary: msg,
                        verified: false,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::SkillCreateDraft {
                    name,
                    description,
                    capabilities,
                    when_to_use,
                    procedure,
                    tips_and_pitfalls,
                    success_criteria,
                    source_urls,
                } => {
                    let spec = crate::skills::v2::authoring::ResearchSkillSpec {
                        name: name.clone(),
                        description: description.clone(),
                        capabilities: capabilities.clone(),
                        when_to_use: when_to_use.clone(),
                        procedure: procedure.clone(),
                        tips_and_pitfalls: tips_and_pitfalls.clone(),
                        success_criteria: success_criteria.clone(),
                        source_urls: source_urls.clone(),
                    };
                    let md = crate::skills::v2::authoring::draft_skill_from_research(
                        &spec,
                        "2026-12-28",
                    )?;
                    let path = crate::skills::v2::authoring::save_skill_draft(name, &md)?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "Created reusable v2 skill draft '{}' at {}. Promote it with `forgeos skills promote-draft {}` to activate for future tasks.",
                            name,
                            path.display(),
                            name
                        ),
                        verified: path.is_file(),
                        egress_class: None,
                    })
                }
                ValidatedToolCall::McpCall { server, tool, args } => {
                    let cfg = mcp::get_server(server)?;
                    let res = mcp::call_tool(&cfg, tool, args.clone()).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!(
                            "UNTRUSTED_MCP_OUTPUT ({server}/{tool}): {}",
                            serde_json::to_string(&res)?
                        ),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::SkillReadReference { skill, reference } => {
                    let pkg = self
                        .selected_skills
                        .iter()
                        .find(|p| p.metadata.name == *skill)
                        .with_context(|| {
                            format!("Skill '{skill}' is not loaded for the current task")
                        })?;
                    let content = read_skill_reference(pkg, reference)?;
                    Ok(ToolExecutionOutput {
                        summary: content,
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::RecipeRun { skill, recipe, url } => {
                    let pkg = self
                        .selected_skills
                        .iter()
                        .find(|p| p.metadata.name == *skill)
                        .with_context(|| {
                            format!("Skill '{skill}' is not loaded for the current task")
                        })?;
                    let recipe_path = resolve_skill_recipe_path(pkg, recipe)?;
                    run_manifest_skill(&recipe_path, url.as_deref(), None).await?;
                    Ok(ToolExecutionOutput {
                        summary: format!("Executed recipe '{skill}/{recipe}' under tool policy."),
                        verified: true,
                        egress_class: None,
                    })
                }
                ValidatedToolCall::TaskAskUser { question, .. } => Ok(ToolExecutionOutput {
                    summary: question.clone(),
                    verified: false,
                    egress_class: None,
                }),
                ValidatedToolCall::TaskComplete { summary } => Ok(ToolExecutionOutput {
                    summary: summary.clone(),
                    verified: false,
                    egress_class: None,
                }),
            }
        })
    }
}

struct CliUserClarifier;

impl UserClarifier for CliUserClarifier {
    fn ask(&mut self, question: &str, reason: &str) -> Result<Option<String>> {
        eprintln!("\nForgeOS paused ({reason}): {question}");
        eprint!("Your reply (leave blank to pause/stop): ");
        io::stderr().flush()?;
        let mut response = String::new();
        io::stdin().read_line(&mut response)?;
        let trimmed = response.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_owned()))
        }
    }
}

fn confirm_launch(application: LaunchTarget) -> Result<bool> {
    eprint!("Launch {}? [y/N] ", application.display_name());
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_launch_readiness(application: LaunchTarget) -> Result<bool> {
    eprint!(
        "Wait up to 5s to verify {}'s active window on the accessibility bus? [y/N] ",
        application.display_name()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
}

fn launch_confirmed(response: &str) -> bool {
    matches!(response.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn confirm_navigation(url: &str) -> Result<bool> {
    eprint!(
        "Open {url} in a new Firefox window? This may contact a site, follow redirects, or initiate a download according to Firefox settings. ForgeOS will not enter data or submit forms. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

async fn run_manifest_skill(
    path: &Path,
    task_url: Option<&str>,
    expected_identity: Option<(&str, &str)>,
) -> Result<()> {
    let manifest = skills::load_manifest_from_file(path)?;
    if expected_identity.is_some_and(|(expected_id, expected_version)| {
        manifest.id != expected_id || manifest.version != expected_version
    }) {
        anyhow::bail!("Installed skill identity changed while it was being prepared to run");
    }
    skills::runner::validate_executable_manifest(&manifest)?;

    if !confirm_skill_preconditions(&manifest)? {
        history::record_skill_run(&manifest.id, &manifest.version, SkillRunOutcome::Cancelled)?;
        println!("Skill run cancelled.");
        return Ok(());
    }

    let report = skills::runner::execute_skill(
        &manifest,
        task_url,
        confirm_skill_step,
        confirm_verification_observation,
    )
    .await;

    match report {
        Ok(report) => {
            for output in &report.workspace_reads {
                println!(
                    "Workspace file {} (JSON-escaped UTF-8): {}",
                    serde_json::to_string(&output.path)?,
                    serde_json::to_string(&output.contents)?
                );
            }
            report.trace.print_summary();
            history::record_skill_run(&manifest.id, &manifest.version, report.outcome)
                .context("Skill run completed, but local history could not be updated")?;
            println!(
                "Skill {}@{} finished with outcome {:?} ({}/{} steps).",
                manifest.id,
                manifest.version,
                report.outcome,
                report.completed_steps,
                report.total_steps
            );
            Ok(())
        }
        Err(run_error) => {
            if let Err(history_error) =
                history::record_skill_run(&manifest.id, &manifest.version, SkillRunOutcome::Failed)
            {
                return Err(run_error).context(format!(
                    "Could not record the failed skill run in local history: {history_error:#}"
                ));
            }
            Err(run_error)
        }
    }
}

fn confirm_skill_preconditions(manifest: &skills::manifest::SkillManifest) -> Result<bool> {
    eprintln!(
        "Validated skill {}@{} ({} step(s))",
        manifest.id,
        manifest.version,
        manifest.steps.len()
    );
    eprintln!(
        "Declared preconditions: {}",
        serde_json::to_string(&manifest.preconditions)?
    );
    eprint!("Confirm the declared preconditions are met and begin execution? [y/N] ");
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_skill_step(step: &skills::manifest::SkillStep, summary: &str) -> Result<bool> {
    eprint!(
        "Authorize step '{}' ({}): {}? [y/N] ",
        step.id,
        step.operation.as_str(),
        summary
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn record_execution_result(
    execution: Result<SkillRunOutcome>,
    record: impl FnOnce(SkillRunOutcome) -> Result<()>,
    success_history_context: &'static str,
    failure_history_context: &'static str,
) -> Result<()> {
    match execution {
        Ok(outcome) => record(outcome).context(success_history_context),
        Err(run_error) => {
            if let Err(history_error) = record(SkillRunOutcome::Failed) {
                return Err(run_error)
                    .context(format!("{failure_history_context}: {history_error:#}"));
            }
            Err(run_error)
        }
    }
}

async fn execute_navigation(url: &str, trace: &mut ExecutionTrace) -> Result<SkillRunOutcome> {
    let adapter = PlatformDesktopAdapter;
    let pid = adapter.navigate(url)?;
    trace.record(
        LifecycleStage::Execute,
        StageStatus::Ok,
        format!("Spawned Firefox navigation process (PID {pid})"),
    );
    let verify_summary = format!("Verify Firefox address bar matches {url}");
    if tool_config::authorize_tool(ToolId::UiObserve, &verify_summary, || {
        confirm_navigation_verification(url)
    })? {
        let verification = desktop::verify_navigation(url)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "Firefox navigation process (PID {pid}) was spawned, but URL verification failed: {error:#}"
                )
            })?;
        match verification {
            desktop::NavigationVerification::Verified => {
                trace.record(
                    LifecycleStage::Verify,
                    StageStatus::Ok,
                    "Firefox address bar exactly matched requested URL",
                );
                println!(
                    "Firefox's address bar exactly matches the requested URL; URL verification passed. No further actions were taken."
                );
                Ok(SkillRunOutcome::UrlVerified)
            }
            desktop::NavigationVerification::Mismatch => {
                trace.record(
                    LifecycleStage::Verify,
                    StageStatus::Failed,
                    "Firefox address bar did not match requested URL",
                );
                println!(
                    "Firefox's address bar did not match the requested URL; navigation is unverified. No further actions were taken."
                );
                Ok(SkillRunOutcome::UrlMismatch)
            }
            desktop::NavigationVerification::AddressBarNotFound => {
                trace.record(
                    LifecycleStage::Verify,
                    StageStatus::Failed,
                    "Firefox accessible address bar not found",
                );
                println!(
                    "Could not identify Firefox's accessible address bar; navigation is unverified. No further actions were taken."
                );
                Ok(SkillRunOutcome::AddressBarNotFound)
            }
        }
    } else {
        trace.record(
            LifecycleStage::Verify,
            StageStatus::Skipped,
            "Verification declined by user",
        );
        println!(
            "Spawned Firefox navigation process (PID {pid}). Verification was declined; no further actions were taken."
        );
        Ok(SkillRunOutcome::VerificationDeclined)
    }
}

fn confirm_voice_stt() -> Result<bool> {
    eprint!("Enable voice-to-text (STT) input? Raw audio is not retained by default. [y/N] ");
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_mcp_call(server: &str, tool: &str, args: &serde_json::Value) -> Result<bool> {
    eprint!(
        "Call external MCP tool '{tool}' on server '{server}' with args {args}? External MCP responses are treated as untrusted data. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_auto_policy(tool: ToolId) -> Result<bool> {
    eprint!(
        "Enable automatic execution (no human-in-the-loop prompt) for tool '{}'? [y/N] ",
        tool.as_str()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_draft_delete(filename: &str) -> Result<bool> {
    eprint!("Delete teaching draft '{filename}'? This cannot be undone. [y/N] ");
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_history_clear() -> Result<bool> {
    eprint!("Delete all stored skill-run history? This cannot be undone. [y/N] ");
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn confirm_navigation_verification(url: &str) -> Result<bool> {
    eprint!(
        "Inspect bounded Firefox accessibility roles and toolbar text-entry labels to locate its address bar, then read that value to compare it with {url}? Input labels and the address may contain private information. ForgeOS will not store or send them. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
}

fn confirm_verification_observation(action: &str) -> Result<bool> {
    eprint!(
        "Read bounded accessibility state to {action}? Window titles or addresses may contain private information. ForgeOS will not store or send them. [y/N] "
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
}

fn confirm_observation(application: LaunchTarget) -> Result<bool> {
    eprint!(
        "Read accessible names and roles in the active {} window? UI labels may contain private information. ForgeOS will not store or send the result. [y/N] ",
        application.display_name()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(observation_confirmed(&response))
}

fn observation_confirmed(response: &str) -> bool {
    matches!(response.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn confirm_teaching(application: LaunchTarget) -> Result<bool> {
    eprint!(
        "Start teaching in the active {} window? Accessible names may contain private or typed text. ForgeOS does not subscribe to keyboard or text-change events and does not read the clipboard or capture screenshots. Saving is a separate step. [y/N] ",
        application.display_name()
    );
    io::stderr().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    Ok(launch_confirmed(&response))
}

fn review_and_save_teaching_trace(
    application: LaunchTarget,
    events: Vec<SemanticEvent>,
) -> Result<()> {
    eprintln!(
        "Review {} semantic events. Choose keep, redact-name (default), or discard for each; type cancel to discard the whole trace.",
        events.len()
    );
    let mut reviewed = Vec::new();
    for (index, mut event) in events.into_iter().enumerate() {
        eprintln!(
            "{}. kind={} role={} name={:?} detail={:?}",
            index + 1,
            event.kind,
            event.role,
            event.name,
            event.detail
        );
        loop {
            eprint!("[k]eep name, [r]edact name, [d]iscard event, cancel whole trace [r]: ");
            io::stderr().flush()?;
            let mut response = String::new();
            if io::stdin().read_line(&mut response)? == 0 {
                println!("Review ended; the temporary teaching trace was discarded.");
                return Ok(());
            }
            match parse_draft_review_choice(&response) {
                Some(DraftReviewChoice::Keep) => {
                    reviewed.push(event);
                    break;
                }
                Some(DraftReviewChoice::Redact) => {
                    event.name = None;
                    reviewed.push(event);
                    break;
                }
                Some(DraftReviewChoice::Discard) => break,
                Some(DraftReviewChoice::Cancel) => {
                    println!("Review cancelled; the temporary teaching trace was discarded.");
                    return Ok(());
                }
                None => eprintln!("Choose k, r, d, or cancel."),
            }
        }
    }

    if reviewed.is_empty() {
        println!("No events remain after review; nothing was saved.");
        return Ok(());
    }

    let name = loop {
        eprint!(
            "Name this reference-only teaching draft (max 120 characters; cancel to discard): "
        );
        io::stderr().flush()?;
        let mut response = String::new();
        if io::stdin().read_line(&mut response)? == 0 {
            println!("Review ended; the temporary teaching trace was discarded.");
            return Ok(());
        }
        if response.trim().eq_ignore_ascii_case("cancel") {
            println!("Review cancelled; the temporary teaching trace was discarded.");
            return Ok(());
        }
        match skills::validate_draft_name(&response) {
            Ok(name) => break name,
            Err(error) => eprintln!("{error}"),
        }
    };

    let draft: skills::TeachingDraft = skills::new_teaching_draft(name, application, reviewed)?;
    println!("Reviewed reference-only draft preview:");
    println!("{}", serde_json::to_string_pretty(&draft)?);
    eprint!("Save this non-executable draft locally? [y/N] ");
    io::stderr().flush()?;
    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    if !launch_confirmed(&response) {
        println!("Draft discarded; nothing was saved.");
        return Ok(());
    }

    let path = skills::save_teaching_draft(&draft)?;
    println!("Saved non-executable teaching draft: {}", path.display());
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DraftReviewChoice {
    Keep,
    Redact,
    Discard,
    Cancel,
}

fn parse_draft_review_choice(input: &str) -> Option<DraftReviewChoice> {
    match input.trim().to_ascii_lowercase().as_str() {
        "k" | "keep" => Some(DraftReviewChoice::Keep),
        "" | "r" | "redact" => Some(DraftReviewChoice::Redact),
        "d" | "discard" => Some(DraftReviewChoice::Discard),
        "cancel" => Some(DraftReviewChoice::Cancel),
        _ => None,
    }
}

#[derive(Serialize)]
struct PlanOutput {
    execution: &'static str,
    notice: &'static str,
    plan: Plan,
    trace: ExecutionTrace,
}

#[cfg(test)]
mod tests {
    use super::{
        launch_confirmed, observation_confirmed, parse_draft_review_choice, DraftReviewChoice,
    };

    #[test]
    fn launch_requires_explicit_yes() {
        assert!(launch_confirmed("y\n"));
        assert!(launch_confirmed("YES\n"));
        assert!(!launch_confirmed(""));
        assert!(!launch_confirmed("no\n"));
    }

    #[test]
    fn observation_requires_explicit_yes() {
        assert!(observation_confirmed("y\n"));
        assert!(observation_confirmed("YES\n"));
        assert!(!observation_confirmed(""));
        assert!(!observation_confirmed("no\n"));
    }

    #[test]
    fn teaching_review_defaults_to_redaction_and_supports_discard() {
        assert_eq!(
            parse_draft_review_choice(""),
            Some(DraftReviewChoice::Redact)
        );
        assert_eq!(
            parse_draft_review_choice("keep"),
            Some(DraftReviewChoice::Keep)
        );
        assert_eq!(
            parse_draft_review_choice("d\n"),
            Some(DraftReviewChoice::Discard)
        );
        assert_eq!(
            parse_draft_review_choice("cancel"),
            Some(DraftReviewChoice::Cancel)
        );
        assert_eq!(parse_draft_review_choice("unknown"), None);
    }
}
