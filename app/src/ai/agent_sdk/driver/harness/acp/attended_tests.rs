use instant::Instant;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use warpui::{App, ViewHandle};

use super::*;
use crate::ai::agent::AIAgentInput;
use crate::ai::blocklist::BlocklistAIHistoryModel;
use crate::test_util::add_window_with_terminal;
use crate::test_util::terminal::initialize_app_for_terminal_view;

fn request(
    pane: &mut Pane,
    conversation: AIConversationId,
) -> (RequestKey, oneshot::Receiver<Decision>) {
    let key = RequestKey {
        conversation,
        session: "fixture".into(),
        request: InboundRequestId::new(&json!(1)),
        occurrence: Uuid::new_v4(),
    };
    let (answer, wait) = oneshot::channel();
    pane.pending.push_back(Pending {
        key: key.clone(),
        description: "write".into(),
        allow: Some("yes".into()),
        answer,
    });
    (key, wait)
}

#[test]
fn cancelled_turn_keeps_the_session_resumable_unless_a_tool_outcome_is_unknown() {
    assert!(session_stays_idle(&StopReason::EndTurn, false));
    assert!(session_stays_idle(&StopReason::Cancelled, false));
    assert!(!session_stays_idle(&StopReason::Cancelled, true));
    assert!(!session_stays_idle(&StopReason::Refusal, false));
    assert!(!session_stays_idle(&StopReason::MaxTokens, false));
}

#[test]
fn late_allow_after_cancel_cannot_resolve_a_sibling_request() {
    let mut alpha = Pane::new(PathBuf::new());
    let mut beta = Pane::new(PathBuf::new());
    let (a, mut first) = request(&mut alpha, AIConversationId::new());
    let (b, mut second) = request(&mut beta, AIConversationId::new());
    assert!(alpha.answer(&a, Decision::Cancel));
    assert!(matches!(first.try_recv(), Ok(Some(Decision::Cancel))));
    assert!(!alpha.answer(&a, Decision::Allow));
    assert!(!beta.answer(&a, Decision::Allow));
    assert!(matches!(second.try_recv(), Ok(None)));
    assert!(beta.answer(&b, Decision::Allow));
    assert!(matches!(second.try_recv(), Ok(Some(Decision::Allow))));
    assert!(!beta.answer(&b, Decision::Allow));
}

#[test]
fn reused_wire_id_requires_a_fresh_decision() {
    let mut pane = Pane::new(PathBuf::new());
    let conversation = AIConversationId::new();
    let (old, _first) = request(&mut pane, conversation);
    assert!(pane.answer(&old, Decision::Deny));
    let (new, mut second) = request(&mut pane, conversation);
    assert!(!pane.answer(&old, Decision::Allow));
    assert!(pane.answer(&new, Decision::Deny));
    assert!(matches!(second.try_recv(), Ok(Some(Decision::Deny))));
}

#[test]
fn configured_context_must_be_readable_before_a_turn_can_start() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("instructions.md");
    assert!(TurnPrompt::pin("task", Some(&path)).is_err());
    std::fs::write(&path, "  \n").unwrap();
    assert!(TurnPrompt::pin("task", Some(&path)).is_err());
}

#[test]
#[ignore = "run via research/scripts/pi-acp-context.cjs with the pinned local Pi packages"]
fn shared_context_reaches_independent_pi_conversations() {
    async fn wait_for_turn(app: &mut App, terminal: &ViewHandle<TerminalView>) -> String {
        let timeout = Instant::now() + Duration::from_secs(30);
        loop {
            let (running, status) = terminal.read(app, |view, _| {
                let pane = view.attended_pi.as_ref().unwrap();
                (pane.conversation.is_some(), pane.status.clone())
            });
            if !running {
                return status;
            }
            assert!(Instant::now() < timeout, "Pi timed out: {status}");
            async_io::Timer::after(Duration::from_millis(20)).await;
        }
    }

    async fn finish(app: &mut App, terminal: &ViewHandle<TerminalView>) {
        assert_eq!(wait_for_turn(app, terminal).await, "Pi · EndTurn");
    }

    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let alpha = add_window_with_terminal(&mut app, None);
        let beta = add_window_with_terminal(&mut app, None);
        let source = PathBuf::from(std::env::var_os("WARP_PI_PROJECT_INSTRUCTIONS").unwrap());
        let root = source.parent().unwrap();
        let type_prompt = |app: &mut App, terminal: &ViewHandle<TerminalView>, task: &str| {
            let input = terminal.read(app, |view, _| view.input().clone());
            input.update(app, |input, ctx| {
                input.user_replace_editor_text(task, ctx);
                input.input_enter(ctx);
            });
        };
        let launch =
            |app: &mut App, terminal: &ViewHandle<TerminalView>, name: &str, task: &str| {
                terminal.update(app, |view, ctx| compose(view, root.join(name), ctx));
                type_prompt(app, terminal, task);
                terminal.read(app, |view, ctx| view.active_conversation_id(ctx).unwrap())
            };
        let queries = |app: &App, id| {
            app.read(|ctx| {
                BlocklistAIHistoryModel::as_ref(ctx)
                    .conversation(&id)
                    .unwrap()
                    .root_task_exchanges()
                    .flat_map(|exchange| exchange.input.iter())
                    .filter_map(|input| match input {
                        AIAgentInput::UserQuery { query, .. } => Some(query.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
        };
        let beta_session = |app: &App| {
            beta.read(app, |view, ctx| {
                let session = view
                    .attended_pi
                    .as_ref()
                    .unwrap()
                    .idle_session
                    .as_ref()
                    .unwrap();
                assert_eq!(view.active_conversation_id(ctx), Some(session.conversation));
                (session.conversation, session.id.clone(), session.child.id())
            })
        };
        let a = launch(&mut app, &alpha, "alpha", "alpha-private-task");
        let b = launch(&mut app, &beta, "beta", "beta-private-first-task");
        finish(&mut app, &beta).await;
        let first_session = beta_session(&app);
        assert_eq!(first_session.0, b);
        assert_ne!(a, b);
        let first_hash = format!("{:x}", Sha256::digest(std::fs::read(&source).unwrap()));
        let alpha_query = format!(
            "alpha-private-task\n\nProject context {}",
            &first_hash[..12]
        );
        let beta_query = format!(
            "beta-private-first-task\n\nProject context {}",
            &first_hash[..12]
        );
        assert_eq!(queries(&app, a), [alpha_query.as_str()]);
        assert_eq!(queries(&app, b), [beta_query.as_str()]);
        assert!(alpha.read(
            &app,
            |view, _| view.attended_pi.as_ref().unwrap().conversation == Some(a)
        ));

        std::fs::rename(root.join("next-instructions.md"), &source).unwrap();
        let second_hash = format!("{:x}", Sha256::digest(std::fs::read(&source).unwrap()));
        assert_ne!(first_hash, second_hash);
        type_prompt(&mut app, &beta, "beta-private-follow-up");
        finish(&mut app, &beta).await;
        assert_eq!(beta_session(&app), first_session);
        assert_eq!(
            queries(&app, b),
            [
                beta_query,
                format!(
                    "beta-private-follow-up\n\nProject context {}",
                    &second_hash[..12]
                ),
            ]
        );
        let exit = beta.update(&mut app, |view, _| {
            let child = &mut view
                .attended_pi
                .as_mut()
                .unwrap()
                .idle_session
                .as_mut()
                .unwrap()
                .child;
            child.kill().unwrap();
            child.status()
        });
        assert!(!exit.await.unwrap().success());
        let prior_queries = queries(&app, b);
        let session_map: Value = serde_json::from_slice(
            &std::fs::read(root.join("beta/.pi/pi-acp/session-map.json")).unwrap(),
        )
        .unwrap();
        let transcript = PathBuf::from(
            session_map["sessions"][&first_session.1]["sessionFile"]
                .as_str()
                .unwrap(),
        );
        let saved = root.join("saved-beta.jsonl");
        std::fs::rename(&transcript, &saved).unwrap();
        beta.update(&mut app, |view, ctx| {
            start_turn(
                view,
                Launch::FollowUp(b),
                "beta-private-missing-transcript",
                ctx,
            );
        });
        assert!(
            wait_for_turn(&mut app, &beta)
                .await
                .contains("Could not restore the previous Pi session")
        );
        assert_eq!(queries(&app, b), prior_queries);

        std::fs::rename(saved, transcript).unwrap();
        beta.update(&mut app, |view, ctx| {
            start_turn(view, Launch::FollowUp(b), "beta-private-recovered", ctx);
        });
        finish(&mut app, &beta).await;
        let recovered = beta_session(&app);
        assert_eq!(recovered.0, b);
        assert_eq!(recovered.1, first_session.1);
        assert_ne!(recovered.2, first_session.2);
        let mut expected = prior_queries;
        expected.push(format!(
            "beta-private-recovered\n\nProject context {}",
            &second_hash[..12]
        ));
        assert_eq!(queries(&app, b), expected);
        beta.update(&mut app, |view, ctx| {
            start_turn(view, Launch::FollowUp(b), "beta-private-interrupted", ctx);
        });
        let timeout = Instant::now() + Duration::from_secs(30);
        let pending_key = loop {
            if let Some(key) = beta.read(&app, |view, _| {
                let pending = view.attended_pi.as_ref()?.pending.front()?;
                assert!(pending.description.contains("Fixture write completed"));
                Some(pending.key.clone())
            }) {
                break key;
            }
            assert!(
                Instant::now() < timeout,
                "timed out waiting for held write result"
            );
            async_io::Timer::after(Duration::from_millis(20)).await;
        };
        assert_eq!(
            std::fs::read_to_string(root.join("beta/beta-private-marker.txt")).unwrap(),
            "beta-private-effect"
        );
        kill(
            Pid::from_raw(recovered.2.try_into().unwrap()),
            Signal::SIGKILL,
        )
        .unwrap();
        let status = wait_for_turn(&mut app, &beta).await;
        assert!(status.contains("tool outcome is unknown"), "{status}");
        app.read(|ctx| {
            let history = BlocklistAIHistoryModel::as_ref(ctx);
            let error = history
                .conversation(&b)
                .unwrap()
                .status_error_message()
                .unwrap();
            assert!(error.contains("tool outcome is unknown"), "{error}");
        });
        beta.update(&mut app, |view, ctx| {
            assert!(
                !view
                    .attended_pi
                    .as_mut()
                    .unwrap()
                    .answer(&pending_key, Decision::Allow)
            );
            start_turn(view, Launch::FollowUp(b), "beta-private-stale-retry", ctx);
        });
        expected.push(format!(
            "beta-private-interrupted\n\nProject context {}",
            &second_hash[..12]
        ));
        assert_eq!(queries(&app, b), expected);

        let handoff = |app: &mut App, id| {
            beta.update(app, |view, ctx| {
                handle_action(view, &Action::Handoff(id), ctx);
                handle_action(view, &Action::Handoff(id), ctx);
            });
        };
        let adapter = beta.update(&mut app, |view, _| {
            std::mem::replace(
                &mut view.attended_pi.as_mut().unwrap().adapter,
                root.join("missing-adapter"),
            )
        });
        handoff(&mut app, b);
        assert_eq!(
            beta.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(b)
        );
        assert_ne!(wait_for_turn(&mut app, &beta).await, "Pi · EndTurn");
        assert_eq!(
            beta.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(b)
        );
        beta.update(&mut app, |view, _| {
            view.attended_pi.as_mut().unwrap().adapter = adapter
        });
        handoff(&mut app, b);
        finish(&mut app, &beta).await;
        let idle = beta_session(&app);
        assert_ne!(idle.0, b);
        assert_ne!(idle.1, recovered.1);
        assert_eq!(queries(&app, b), expected);
        let opening = queries(&app, idle.0);
        assert_eq!(opening.len(), 1);
        assert!(opening[0].contains(&b.to_string()));
        assert!(opening[0].contains("COBALT-82"));

        handoff(&mut app, idle.0);
        let timeout = Instant::now() + Duration::from_secs(30);
        let streaming = loop {
            let active = beta
                .read(&app, |view, ctx| view.active_conversation_id(ctx))
                .unwrap();
            if active != idle.0 && app.read(|ctx| {
                BlocklistAIHistoryModel::as_ref(ctx).conversation(&active).unwrap().all_linearized_messages().iter().any(|m|
                    matches!(&m.message, Some(warp_multi_agent_api::message::Message::AgentOutput(o)) if o.text.contains("streaming-checkpoint")))
            }) { break active; }
            assert!(
                Instant::now() < timeout,
                "timed out waiting for streaming handoff output"
            );
            async_io::Timer::after(Duration::from_millis(20)).await;
        };
        handoff(&mut app, streaming);
        let timeout = Instant::now() + Duration::from_secs(30);
        let key = loop {
            if let Some(key) = beta.read(&app, |view, _| {
                view.attended_pi
                    .as_ref()?
                    .pending
                    .front()
                    .map(|p| p.key.clone())
            }) {
                break key;
            }
            assert!(
                Instant::now() < timeout,
                "timed out waiting for handoff permission"
            );
            async_io::Timer::after(Duration::from_millis(20)).await;
        };
        assert_ne!(key.conversation, streaming);
        handoff(&mut app, key.conversation);
        beta.update(&mut app, |view, _| {
            assert!(
                !view
                    .attended_pi
                    .as_mut()
                    .unwrap()
                    .answer(&key, Decision::Allow)
            )
        });
        finish(&mut app, &beta).await;
        let after_permission = beta_session(&app);
        assert_ne!(after_permission.0, key.conversation);
        assert_ne!(after_permission.1, key.session);
        assert_eq!(queries(&app, after_permission.0).len(), 1);
        let source_queries = queries(&app, key.conversation);
        type_prompt(&mut app, &beta, "continue");
        finish(&mut app, &beta).await;
        assert_eq!(beta_session(&app), after_permission);
        assert_eq!(
            queries(&app, after_permission.0)[1..],
            [format!(
                "continue\n\nProject context {}",
                &second_hash[..12]
            )]
        );
        beta.update(&mut app, |view, ctx| {
            handle_action(view, &Action::OpenSource(key.conversation), ctx)
        });
        assert_eq!(
            beta.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(key.conversation)
        );
        assert_eq!(queries(&app, key.conversation), source_queries);
        let fresh = launch(&mut app, &beta, "beta", "beta-private-second-task");
        finish(&mut app, &beta).await;
        assert_ne!(fresh, b);
        assert_ne!(beta_session(&app).1, first_session.1);
        assert_eq!(
            queries(&app, fresh),
            [format!(
                "beta-private-second-task\n\nProject context {}",
                &second_hash[..12]
            )]
        );
        finish(&mut app, &alpha).await;
        assert_eq!(queries(&app, a), [alpha_query]);
    });
}

#[test]
#[ignore = "run via research/scripts/pi-acp-restart.cjs with the pinned local Pi packages"]
fn attended_pi_restores_across_processes() {
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    use ::persistence::model::{AgentConversation, AgentConversationRecord};
    use prost::Message as _;
    use serde::Serialize;
    use warp_features::FeatureFlag;
    use warp_multi_agent_api::Task;
    use warp_multi_agent_api::message::Message;
    use warpui::SingletonEntity;

    use crate::GlobalResourceHandlesProvider;
    use crate::ai::restored_conversations::RestoredAgentConversations;
    use crate::persistence::ModelEvent;
    use crate::terminal::view::ConversationRestorationInNewPaneType;

    #[derive(Deserialize, Serialize)]
    struct Snapshot {
        conversation_data: String,
        tasks: Vec<Vec<u8>>,
    }

    #[derive(Deserialize, Serialize)]
    struct Restart {
        source: AIConversationId,
        destination: AIConversationId,
        pi_session: String,
        sibling: (AIConversationId, String),
        interrupted: AIConversationId,
        history: BTreeMap<String, Snapshot>,
    }

    async fn wait_for<T>(
        app: &mut App,
        view: &ViewHandle<TerminalView>,
        message: &str,
        mut observe: impl FnMut(&TerminalView, &AppContext) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(value) = view.read(app, &mut observe) {
                return value;
            }
            assert!(Instant::now() < deadline, "{message}");
            async_io::Timer::after(Duration::from_millis(20)).await;
        }
    }

    async fn finish(app: &mut App, view: &ViewHandle<TerminalView>) -> (AIConversationId, String) {
        wait_for(app, view, "Pi did not finish the turn", |view, ctx| {
            let pane = view.attended_pi.as_ref().unwrap();
            if pane.conversation.is_some() {
                return None;
            }
            assert_eq!(pane.status, "Pi · EndTurn");
            let session = pane.idle_session.as_ref().unwrap();
            assert_eq!(view.active_conversation_id(ctx), Some(session.conversation));
            Some((session.conversation, session.id.clone()))
        })
        .await
    }

    fn type_prompt(app: &mut App, terminal: &ViewHandle<TerminalView>, task: &str) {
        let input = terminal.read(app, |view, _| view.input().clone());
        input.update(app, |input, ctx| {
            input.user_replace_editor_text(task, ctx);
            input.input_enter(ctx);
        });
    }

    fn assert_history(app: &App, id: AIConversationId, prompts: &[&str], replies: &[&str]) {
        app.read(|ctx| {
            let history = BlocklistAIHistoryModel::as_ref(ctx);
            let conversation = history.conversation(&id).unwrap();
            let queries = conversation
                .root_task_exchanges()
                .flat_map(|exchange| exchange.input.iter())
                .filter_map(|input| match input {
                    AIAgentInput::UserQuery { query, .. } => Some(query.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(queries.len(), prompts.len(), "{queries:?}");
            for (query, prompt) in queries.iter().zip(prompts) {
                assert!(query.starts_with(prompt), "{query}");
            }

            let messages = conversation.all_linearized_messages();
            for reply in replies {
                let matches = messages
                    .iter()
                    .filter(|message| {
                        matches!(&message.message, Some(Message::AgentOutput(output)) if output.text.trim() == *reply)
                    })
                    .count();
                assert_eq!(matches, 1, "expected one copy of {reply} in {messages:?}");
            }
        });
    }

    App::test((), |mut app| async move {
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        initialize_app_for_terminal_view(&mut app);
        let root = PathBuf::from(std::env::var_os("WARP_PI_PROJECT_INSTRUCTIONS").unwrap());
        let root = root.parent().unwrap();
        let snapshot_file = root.join("restart-history.json");
        let phase = std::env::var("WARP_PI_RESTART_PHASE").unwrap();
        let alpha = add_window_with_terminal(&mut app, None);
        let beta = add_window_with_terminal(&mut app, None);

        let interrupted_view = add_window_with_terminal(&mut app, None);
        let started = add_window_with_terminal(&mut app, None);
        let failed = add_window_with_terminal(&mut app, None);
        let start_id = Uuid::from_u128(4);
        let failed_id = Uuid::from_u128(5);
        let started_file = root.join("started-ids.json");

        if phase == "seed" {
            let (sender, receiver) = mpsc::sync_channel(256);
            app.update(|ctx| {
                GlobalResourceHandlesProvider::handle(ctx).update(ctx, |handles, _| {
                    handles.set_model_event_sender_for_test(sender)
                });
            });
            alpha.update(&mut app, |view, ctx| compose(view, root.join("alpha"), ctx));
            type_prompt(&mut app, &alpha, "alpha-private-original");
            let (source, source_session) = finish(&mut app, &alpha).await;
            alpha.update(&mut app, |view, ctx| {
                handle_action(view, &Action::Handoff(source), ctx)
            });
            let (destination, pi_session) = finish(&mut app, &alpha).await;
            assert_ne!(destination, source);
            assert_ne!(pi_session, source_session);

            beta.update(&mut app, |view, ctx| compose(view, root.join("beta"), ctx));
            type_prompt(&mut app, &beta, "beta-private-original");
            let sibling = finish(&mut app, &beta).await;
            interrupted_view.update(&mut app, |view, ctx| compose(view, root.join("beta"), ctx));
            type_prompt(&mut app, &interrupted_view, "beta-private-interrupted");
            let interrupted = wait_for(
                &mut app,
                &interrupted_view,
                "write result was not held",
                |view, _| {
                    let pending = view.attended_pi.as_ref()?.pending.front()?;
                    assert!(pending.description.contains("Fixture write completed"));
                    Some(pending.key.conversation)
                },
            )
            .await;
            assert_eq!(
                std::fs::read_to_string(root.join("beta/beta-private-marker.txt")).unwrap(),
                "beta-private-effect"
            );
            let mut history = BTreeMap::new();
            for event in receiver.try_iter() {
                if let ModelEvent::UpdateMultiAgentConversation {
                    conversation_id,
                    updated_tasks,
                    conversation_data,
                } = event
                {
                    history.insert(
                        conversation_id,
                        Snapshot {
                            tasks: updated_tasks.iter().map(Task::encode_to_vec).collect(),
                            conversation_data: serde_json::to_string(&conversation_data).unwrap(),
                        },
                    );
                }
            }
            assert_eq!(history.len(), 4);
            std::fs::write(
                snapshot_file,
                serde_json::to_vec(&Restart {
                    source,
                    destination,
                    pi_session,
                    sibling,
                    interrupted,
                    history,
                })
                .unwrap(),
            )
            .unwrap();
            // Simulate process loss before Warp or the adapter can settle the active write.
            std::process::exit(73);
        }

        assert!(matches!(phase.as_str(), "restore" | "receipt"));
        let restart: Restart =
            serde_json::from_slice(&std::fs::read(snapshot_file).unwrap()).unwrap();
        let persisted = restart
            .history
            .into_iter()
            .map(|(conversation_id, snapshot)| AgentConversation {
                conversation: AgentConversationRecord {
                    id: 0,
                    conversation_id,
                    conversation_data: snapshot.conversation_data,
                    last_modified_at: chrono::Utc::now().naive_utc(),
                    summary: None,
                },
                tasks: snapshot
                    .tasks
                    .iter()
                    .map(|bytes| Task::decode(bytes.as_slice()).unwrap())
                    .collect(),
            })
            .collect();
        let mut restored = RestoredAgentConversations::new_seeded(persisted);
        alpha.update(&mut app, |view, ctx| {
            view.restore_conversations_on_view_creation(
                ConversationRestorationInNewPaneType::Startup {
                    conversations: vec1::Vec1::try_from_vec(
                        restored.take_conversations(&[restart.source, restart.destination]),
                    )
                    .unwrap(),
                    active_conversation_id: Some(restart.destination),
                },
                ctx,
            );
        });
        beta.update(&mut app, |view, ctx| {
            view.restore_conversations_on_view_creation(
                ConversationRestorationInNewPaneType::Startup {
                    conversations: vec1::Vec1::new(
                        restored.take_conversation(&restart.sibling.0).unwrap(),
                    ),
                    active_conversation_id: Some(restart.sibling.0),
                },
                ctx,
            );
        });
        interrupted_view.update(&mut app, |view, ctx| {
            view.restore_conversations_on_view_creation(
                ConversationRestorationInNewPaneType::Startup {
                    conversations: vec1::Vec1::new(
                        restored.take_conversation(&restart.interrupted).unwrap(),
                    ),
                    active_conversation_id: Some(restart.interrupted),
                },
                ctx,
            );
        });
        let request_id = Uuid::from_u128(1);
        let stop_id = Uuid::from_u128(2);
        let after_stop_id = Uuid::from_u128(3);
        if phase == "receipt" {
            beta.update(&mut app, |view, ctx| {
                assert_eq!(
                    local_send(view, restart.sibling.0, request_id, "continue", ctx).unwrap()["turn_id"],
                    json!(request_id)
                );
                assert_eq!(local_turn_status(view, restart.sibling.0, request_id).unwrap()["state"], "completed");
                assert_eq!(local_turn_status(view, restart.sibling.0, stop_id).unwrap()["state"], "cancelled");
                assert_eq!(local_turn_status(view, restart.sibling.0, after_stop_id).unwrap()["state"], "completed");
                let pane = view.attended_pi.as_ref().unwrap();
                assert!(pane.conversation.is_none(), "retry launched a turn after restart");
            });
            let ids: [AIConversationId; 2] =
                serde_json::from_slice(&std::fs::read(started_file).unwrap()).unwrap();
            assert_eq!(
                local_start_receipt(start_id, &root.join("alpha"), "start fixture").unwrap(),
                Some(json!({ "conversation_id": ids[0], "turn_id": start_id }))
            );
            started.read(&app, |view, _| {
                let status = local_turn_status(view, ids[0], start_id).unwrap();
                assert_eq!(status["state"], "completed");
                let status = local_turn_status(view, ids[1], failed_id).unwrap();
                assert_eq!(status["state"], "failed_to_start");
            });
            return;
        }
        assert_eq!(
            alpha.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(restart.destination)
        );
        assert_eq!(
            interrupted_view.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(restart.interrupted)
        );
        assert_history(
            &app,
            restart.destination,
            &["Continue the task from Warp conversation"],
            &["alpha-destination-reply"],
        );
        interrupted_view.read(&app, |view, _| {
            let pane = view.attended_pi.as_ref().unwrap();
            assert!(
                pane.status.contains("tool outcome is unknown"),
                "{}",
                pane.status
            );
            assert!(pane.pending.is_empty());
        });
        type_prompt(&mut app, &interrupted_view, "beta-private-unsafe-retry");
        assert_history(
            &app,
            restart.interrupted,
            &["beta-private-interrupted"],
            &[],
        );

        type_prompt(&mut app, &alpha, "continue");
        assert_eq!(
            finish(&mut app, &alpha).await,
            (restart.destination, restart.pi_session)
        );
        assert_history(
            &app,
            restart.destination,
            &["Continue the task from Warp conversation", "continue"],
            &["alpha-destination-reply", "alpha-restored-reply"],
        );
        assert_history(
            &app,
            restart.interrupted,
            &["beta-private-interrupted"],
            &[],
        );
        let receipt = beta.update(&mut app, |view, ctx| {
            local_send(view, restart.sibling.0, request_id, "continue", ctx).unwrap()
        });
        assert_eq!(receipt["turn_id"], json!(request_id));
        assert_eq!(finish(&mut app, &beta).await, restart.sibling);
        beta.update(&mut app, |view, ctx| {
            assert_eq!(
                local_send(view, restart.sibling.0, request_id, "continue", ctx).unwrap(),
                receipt
            );
            assert_eq!(
                local_send(view, restart.sibling.0, request_id, "different", ctx)
                    .unwrap_err()
                    .code,
                local_control::ErrorCode::TargetStateConflict
            );
            let session = local_session(view, ctx).unwrap();
            let page = local_read(restart.sibling.0, 0, session, ctx).unwrap();
            assert_eq!(page["session"]["state"], "ready");
            assert!(page["messages"].as_array().unwrap().iter().any(|message| {
                message["role"] == "user"
                    && message["text"].as_str().unwrap().starts_with("continue")
            }));
        });
        assert_history(
            &app,
            restart.sibling.0,
            &["beta-private-original", "continue"],
            &["beta-original-reply", "beta-restored-reply"],
        );
        beta.update(&mut app, |view, ctx| {
            local_send(view, restart.sibling.0, stop_id, "wait for stop", ctx).unwrap();
        });
        wait_for(
            &mut app,
            &beta,
            "newer Beta turn did not reach the provider",
            |view, _| {
                (root.join("stop-streaming").is_file()
                    && local_turn_status(view, restart.sibling.0, stop_id).unwrap()["state"]
                        == "running")
                    .then_some(())
            },
        )
        .await;
        beta.update(&mut app, |view, ctx| {
            assert_eq!(
                local_stop(view, restart.sibling.0, request_id, ctx).unwrap()["state"],
                "completed"
            );
            assert_eq!(
                local_turn_status(view, restart.sibling.0, stop_id).unwrap()["state"],
                "running"
            );
            assert_eq!(
                local_stop(view, restart.sibling.0, stop_id, ctx).unwrap()["state"],
                "cancelling"
            );
        });
        wait_for(
            &mut app,
            &beta,
            "exact stop did not cancel Beta",
            |view, _| {
                let status = local_turn_status(view, restart.sibling.0, stop_id).unwrap();
                (status["state"] == "cancelled").then_some(())
            },
        )
        .await;
        // A stopped turn keeps its Pi session, so the next message is accepted without a
        // restart and the provider sees the stopped prompt once, not replayed.
        beta.update(&mut app, |view, ctx| {
            local_send(view, restart.sibling.0, after_stop_id, "after stop", ctx).unwrap();
        });
        wait_for(
            &mut app,
            &beta,
            "follow-up after stop did not complete",
            |view, _| {
                let status = local_turn_status(view, restart.sibling.0, after_stop_id).unwrap();
                (status["state"] == "completed").then_some(())
            },
        )
        .await;
        let cwd = root.join("alpha");
        let receipt = started.update(&mut app, |view, ctx| {
            local_start(view, cwd.clone(), start_id, "start fixture", ctx).unwrap()
        });
        let (started_id, _) = finish(&mut app, &started).await;
        assert_eq!(
            receipt,
            json!({ "conversation_id": started_id, "turn_id": start_id })
        );
        assert_history(
            &app,
            started_id,
            &["start fixture"],
            &["alpha-started-reply"],
        );
        assert_eq!(
            local_start_receipt(start_id, &cwd, "start fixture").unwrap(),
            Some(receipt)
        );
        assert_eq!(
            local_start_receipt(start_id, &cwd, "different")
                .unwrap_err()
                .code,
            local_control::ErrorCode::TargetStateConflict
        );
        started.update(&mut app, |view, ctx| {
            assert!(!can_start(view, ctx), "a used pane accepted another start");
        });

        let missing = root.join("missing");
        let error = failed.update(&mut app, |view, ctx| {
            local_start(view, missing.clone(), failed_id, "never runs", ctx).unwrap_err()
        });
        assert_eq!(error.code, local_control::ErrorCode::InvalidParams);
        assert_eq!(
            local_start_receipt(failed_id, &missing, "never runs").unwrap(),
            None
        );
        let unprepared = root.join("unprepared");
        std::fs::create_dir(&unprepared).unwrap();
        failed.update(&mut app, |view, ctx| {
            local_start(view, unprepared.clone(), failed_id, "never runs", ctx).unwrap();
        });
        wait_for(
            &mut app,
            &failed,
            "failed start never settled",
            |view, _| {
                view.attended_pi
                    .as_ref()?
                    .conversation
                    .is_none()
                    .then_some(())
            },
        )
        .await;
        let retry = local_start_receipt(failed_id, &unprepared, "never runs").unwrap();
        eprintln!("retry of failed start: {retry:?}");
        let failed_conversation: AIConversationId =
            serde_json::from_value(retry.unwrap()["conversation_id"].clone()).unwrap();
        failed.read(&app, |view, _| {
            let status = local_turn_status(view, failed_conversation, failed_id).unwrap();
            let pane = view.attended_pi.as_ref().unwrap();
            assert_eq!(status["state"], "failed_to_start", "{}", pane.status);
            assert_eq!(status["tool_outcome_unknown"], false);
        });
        std::fs::write(
            started_file,
            serde_json::to_vec(&[started_id, failed_conversation]).unwrap(),
        )
        .unwrap();

        alpha.update(&mut app, |view, ctx| {
            handle_action(view, &Action::OpenSource(restart.source), ctx)
        });
        assert_eq!(
            alpha.read(&app, |view, ctx| view.active_conversation_id(ctx)),
            Some(restart.source)
        );
        assert_history(
            &app,
            restart.source,
            &["alpha-private-original"],
            &["alpha-source-reply"],
        );
    });
}

fn reserved_start(root: &Path, request_id: Uuid, cwd: &Path, message: &str) -> AIConversationId {
    let id = AIConversationId::new();
    let receipt = root.join("submissions").join(format!("{id}-{request_id}"));
    persistence::reserve_submission(&receipt, &prompt_digest(message)).unwrap();
    let start = persistence::Start {
        conversation: id,
        cwd: cwd.into(),
    };
    persistence::reserve_start(root, request_id, &start).unwrap();
    id
}

#[test]
fn start_retry_returns_the_original_ids_and_rejects_a_different_message() {
    let root = tempfile::tempdir().unwrap();
    let (request_id, cwd) = (Uuid::new_v4(), Path::new("/work"));
    assert_eq!(
        start_receipt(root.path(), request_id, cwd, "begin").unwrap(),
        None
    );
    let id = reserved_start(root.path(), request_id, cwd, "begin");
    let receipt = json!({ "conversation_id": id, "turn_id": request_id });
    for message in ["begin", " begin\n"] {
        assert_eq!(
            start_receipt(root.path(), request_id, cwd, message).unwrap(),
            Some(receipt.clone())
        );
    }
    for (cwd, message) in [(cwd, "different"), (Path::new("/other"), "begin")] {
        let error = start_receipt(root.path(), request_id, cwd, message).unwrap_err();
        assert_eq!(error.code, local_control::ErrorCode::TargetStateConflict);
    }
    assert_eq!(
        start_receipt(root.path(), Uuid::new_v4(), cwd, "begin").unwrap(),
        None
    );
}

#[test]
fn start_mapping_is_reserved_once_and_survives_reload() {
    let root = tempfile::tempdir().unwrap();
    let (request_id, cwd) = (Uuid::new_v4(), Path::new("/work"));
    let id = reserved_start(root.path(), request_id, cwd, "begin");
    let duplicate = persistence::Start {
        conversation: AIConversationId::new(),
        cwd: cwd.into(),
    };
    assert!(persistence::reserve_start(root.path(), request_id, &duplicate).is_err());
    let saved = persistence::load_start(root.path(), request_id).unwrap();
    assert_eq!(saved.map(|start| start.conversation), Some(id));
}

#[test]
fn start_receipt_without_a_submission_receipt_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let request_id = Uuid::new_v4();
    let start = persistence::Start {
        conversation: AIConversationId::new(),
        cwd: "/work".into(),
    };
    persistence::reserve_start(root.path(), request_id, &start).unwrap();
    let error = start_receipt(root.path(), request_id, Path::new("/work"), "begin").unwrap_err();
    assert_eq!(error.code, local_control::ErrorCode::Internal);
}
