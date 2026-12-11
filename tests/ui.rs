//! UI tests. These run the real `eframe::App` headlessly via `egui_kittest`
//! with fake clipboard/history adapters and interact through accessible
//! labels. Core state transitions are covered in unit tests; these check the
//! important flows are wired to widgets.

#![allow(clippy::assert_is_empty)]

use std::time::Duration;

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use promptbox::PromptBoxApp;
use promptbox::adapters::clipboard::FakeClipboard;
use promptbox::adapters::openai::FakeRewriter;
use promptbox::adapters::persistence::MemoryStore;
use promptbox::adapters::saver::FakeSaver;
use promptbox::adapters::sink::FakeSink;
use promptbox::adapters::typist::FakeTypist;
use promptbox::core::SessionStatus;
use std::sync::Arc;

fn harness_with(clipboard: FakeClipboard, store: MemoryStore) -> Harness<'static, PromptBoxApp> {
    // Tall enough that the Settings window, including its Save button, is
    // on screen for clicks. The symbol font is installed as the app does,
    // since kittest panics on a glyph no installed font has.
    Harness::builder()
        .with_size(egui::vec2(900.0, 900.0))
        .build_eframe(move |cc| {
            promptbox::ui::install_symbol_font(&cc.egui_ctx);
            PromptBoxApp::with_services(Box::new(clipboard), Box::new(store))
        })
}
fn harness() -> Harness<'static, PromptBoxApp> {
    harness_with(FakeClipboard::default(), MemoryStore::default())
}

fn type_prompt(harness: &mut Harness<'static, PromptBoxApp>, text: &str) {
    let input = harness.get_by_role_and_label(Role::MultilineTextInput, "Prompt");
    input.focus();
    input.type_text(text);
    harness.run_steps(2);
}

#[test]
fn starts_idle_with_empty_prompt() {
    let harness = harness();
    harness.get_by_label("○ Idle");
    assert_eq!(harness.state().core().status(), &SessionStatus::Idle);
    assert!(harness.state().core().doc().is_empty());
}

#[test]
fn typing_edits_the_document_through_the_core() {
    let mut harness = harness();
    type_prompt(&mut harness, "Add tests");
    assert_eq!(harness.state().core().doc().committed(), "Add tests");
    assert_eq!(harness.state().core().doc().history().len(), 1);
}

#[test]
fn send_copies_clears_and_toasts() {
    let mut harness = harness();
    type_prompt(&mut harness, "ship it");
    harness.get_by_label("Send →").click();
    harness.run_steps(2);
    harness.get_by_label("Prompt copied");
    assert_eq!(harness.state().core().doc().committed(), "");
    assert_eq!(harness.state().core().recent()[0].text, "ship it");
}

#[test]
fn failed_clipboard_keeps_prompt_and_shows_error() {
    let clipboard = FakeClipboard {
        fail_with: Some("no clipboard".into()),
        ..Default::default()
    };
    let mut harness = harness_with(clipboard, MemoryStore::default());
    type_prompt(&mut harness, "keep me");
    harness.get_by_label("Send →").click();
    harness.run_steps(2);
    harness.get_by_label("Send failed: no clipboard. Prompt kept.");
    assert_eq!(harness.state().core().doc().committed(), "keep me");
    assert!(harness.state().core().recent().is_empty());
}

#[test]
fn copy_keeps_text() {
    let mut harness = harness();
    type_prompt(&mut harness, "twice");
    harness.get_by_label("Copy").click();
    harness.run_steps(2);
    harness.get_by_label("Copied");
    assert_eq!(harness.state().core().doc().committed(), "twice");
}

#[test]
fn demo_dictation_shows_provisional_then_committed_text() {
    let mut harness = harness();
    harness.get_by_label("Debug").click();
    harness.run_steps(2);
    harness.get_by_label("Demo dictation").click();
    harness.run_steps(2);
    harness.get_by_label("● Listening");

    // First partials arrive after ~850 ms of demo time.
    harness
        .state_mut()
        .advance_time(Duration::from_millis(1000));
    harness.run_steps(2);
    let doc = harness.state().core().doc();
    assert!(doc.provisional().is_some(), "expected provisional text");
    assert_eq!(doc.committed(), "");

    // Far enough for every sentence to be finalized and the demo to stop.
    harness.state_mut().advance_time(Duration::from_secs(120));
    harness.run_steps(3);
    let doc = harness.state().core().doc();
    assert!(doc.provisional().is_none());
    assert!(doc.committed().starts_with("Add a Pydantic model"));
    assert!(doc.committed().ends_with("refactor anything."));
    harness.get_by_label("○ Idle");
}

#[test]
fn typing_after_dictation_continues_after_the_dictated_text() {
    // Later input, typed or dictated, must land after the dictated text,
    // not at wherever egui's own cursor was before dictation started.
    let mut harness = harness();
    type_prompt(&mut harness, "Intro.");
    harness.get_by_label("Debug").click();
    harness.run_steps(2);
    harness.get_by_label("Demo dictation").click();
    harness.run_steps(2);
    harness.state_mut().advance_time(Duration::from_secs(120));
    harness.run_steps(3);
    let committed = harness.state().core().doc().committed().to_owned();
    assert!(
        committed.starts_with("Intro. Add a Pydantic"),
        "{committed}"
    );

    let input = harness.get_by_role_and_label(Role::MultilineTextInput, "Prompt");
    input.focus();
    input.type_text(" Tail.");
    harness.run_steps(2);
    let after = harness.state().core().doc().committed().to_owned();
    assert_eq!(after, format!("{committed} Tail."));

    // A second dictation also lands at the end, not at the old spot.
    harness.get_by_label("Debug").click();
    harness.run_steps(2);
    harness.get_by_label("Demo dictation").click();
    harness.run_steps(2);
    harness.state_mut().advance_time(Duration::from_secs(120));
    harness.run_steps(3);
    let final_text = harness.state().core().doc().committed().to_owned();
    assert!(final_text.starts_with(&after), "{final_text}");
    assert!(final_text.ends_with("refactor anything."));
}

#[test]
fn demo_with_gap_shows_sticky_degraded_state_until_dismissed() {
    let mut harness = harness();
    harness.get_by_label("Debug").click();
    harness.run_steps(2);
    harness.get_by_label("Demo with gap").click();
    harness.run_steps(2);
    harness.state_mut().advance_time(Duration::from_secs(120));
    harness.run_steps(3);
    assert!(matches!(
        harness.state().core().status(),
        SessionStatus::Degraded(_)
    ));
    harness.get_by_label("Dismiss").click();
    harness.run_steps(2);
    harness.get_by_label("○ Idle");
}

#[test]
fn pin_toggle_persists_always_on_top() {
    let mut harness = harness();
    assert!(!harness.state().always_on_top());
    harness.get_by_label("Pin").click();
    harness.run_steps(2);
    assert!(harness.state().always_on_top());
    harness.get_by_label("Pin").click();
    harness.run_steps(2);
    assert!(!harness.state().always_on_top());
}

#[test]
fn dock_button_cycles_corners_starting_top_right() {
    use promptbox::app::Corner;
    let mut harness = harness();
    assert_eq!(harness.state().docked_corner(), None);
    let expected = [
        Corner::TopRight,
        Corner::BottomRight,
        Corner::BottomLeft,
        Corner::TopLeft,
        Corner::TopRight,
    ];
    for corner in expected {
        harness.get_by_label("Dock").click();
        harness.run_steps(2);
        assert_eq!(harness.state().docked_corner(), Some(corner));
    }
}

#[test]
fn delete_sentence_button_and_shortcuts_edit_through_the_core() {
    use egui::{Key, Modifiers};
    let mut harness = harness();
    type_prompt(&mut harness, "Keep this. Drop this.");
    harness.get_by_label("Delete sentence").click();
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "Keep this.");

    // ⌘Z goes to the document history, not egui's text-box undo.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    harness.run_steps(2);
    assert_eq!(
        harness.state().core().doc().committed(),
        "Keep this. Drop this."
    );
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "Keep this.");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Backspace);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "");
    harness.get_by_label("Redo");
}

#[test]
fn shift_enter_starts_a_new_paragraph() {
    use egui::{Key, Modifiers};
    let mut harness = harness();
    type_prompt(&mut harness, "One.");
    harness.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "One.\n\n");
}

#[test]
fn commands_button_opens_the_voice_command_list() {
    let mut harness = harness();
    harness.get_by_label("Commands").click();
    harness.run_steps(2);
    harness.get_by_label("Voice commands");
    harness.get_by_label("Delete the last sentence");
    harness.get_by_label("Copy to the clipboard and clear");
    assert!(harness.state().editor.show_commands);
    harness.get_by_label("Commands").click();
    harness.run_steps(2);
    assert!(!harness.state().editor.show_commands);
}

fn wait_for_ai(harness: &mut Harness<'static, PromptBoxApp>) {
    for _ in 0..50 {
        harness.run_steps(2);
        if !harness.state().core().ai_busy() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("AI rewrite did not finish");
}

#[test]
fn clean_up_button_replaces_prompt_with_ai_reply_and_is_undoable() {
    let mut harness = harness();
    harness
        .state_mut()
        .set_rewriter(Arc::new(FakeRewriter::replying(Ok(
            "Add a Pydantic model.".into(),
        ))));
    type_prompt(&mut harness, "um add a a pydantic model");
    harness.get_by_label("Clean up").click();
    wait_for_ai(&mut harness);
    assert_eq!(
        harness.state().core().doc().committed(),
        "Add a Pydantic model."
    );
    harness.get_by_label("Rewritten. Undo restores the original.");
    harness.get_by_label("Undo").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().core().doc().committed(),
        "um add a a pydantic model"
    );
}

#[test]
fn ai_instruction_box_sends_and_failure_keeps_prompt() {
    use egui::Key;
    let mut harness = harness();
    harness
        .state_mut()
        .set_rewriter(Arc::new(FakeRewriter::replying(Err(
            "quota exceeded".into()
        ))));
    type_prompt(&mut harness, "keep me");
    let input = harness.get_by_role_and_label(Role::TextInput, "AI");
    input.focus();
    input.type_text("make it formal");
    harness.run_steps(2);
    harness.key_press(Key::Enter);
    wait_for_ai(&mut harness);
    assert_eq!(harness.state().core().doc().committed(), "keep me");
    harness.get_by_label("AI rewrite failed: quota exceeded");
    assert_eq!(harness.state().editor.ai_instruction, "");
}

#[test]
fn enhance_dictates_into_the_ai_bar_and_confirm_sends_it() {
    use promptbox::core::AppAction;
    use promptbox::ports::speech::{SpeechEvent, SpeechEventKind};
    let mut harness = harness();
    harness
        .state_mut()
        .set_rewriter(Arc::new(FakeRewriter::replying(Ok(
            "- make the tests pass".into(),
        ))));
    type_prompt(&mut harness, "make the tests pass");
    let ev = |sequence, kind| {
        AppAction::SpeechEventReceived(SpeechEvent {
            session: 1,
            sequence,
            audio_range: 0..0,
            kind,
        })
    };
    harness.state_mut().dispatch(AppAction::SessionStarted(1));
    harness
        .state_mut()
        .dispatch(ev(1, SpeechEventKind::VoiceStarted { utterance: 1 }));
    harness.state_mut().dispatch(ev(
        2,
        SpeechEventKind::Final {
            utterance: 1,
            text: "Zevro enhance".into(),
            confidence: None,
        },
    ));
    harness.state_mut().dispatch(ev(
        3,
        SpeechEventKind::Partial {
            utterance: 2,
            revision: 1,
            text: "Turn this".into(),
        },
    ));
    harness.run_steps(2);
    harness.get_by_label("Turn this");
    assert_eq!(
        harness.state().core().doc().rendered(),
        "make the tests pass"
    );

    harness.state_mut().dispatch(ev(
        4,
        SpeechEventKind::Final {
            utterance: 2,
            text: "Turn this into a list, confirm.".into(),
            confidence: None,
        },
    ));
    harness.run_steps(2);
    assert!(harness.state().core().instruction_capture().is_none());
    wait_for_ai(&mut harness);
    assert_ne!(
        harness.state().core().doc().committed(),
        "make the tests pass"
    );
}

#[test]
fn project_editor_saves_persists_and_corrects_dictation() {
    use promptbox::core::AppAction;
    use promptbox::ports::speech::{SpeechEvent, SpeechEventKind};
    let mut harness = harness();
    harness.get_by_label("Edit").click();
    harness.run_steps(4);
    harness.get_by_label("New").click();
    harness.run_steps(4);
    let name = harness.get_by_role_and_label(Role::TextInput, "Name");
    name.focus();
    name.type_text("Acme");
    harness.run_steps(2);
    let corrections = harness.get_by_role_and_label(Role::MultilineTextInput, "Corrections");
    corrections.focus();
    corrections.type_text("you never sheets => Univer Sheets");
    harness.run_steps(2);
    harness.get_by_label("Save").click();
    harness.run_steps(4);
    assert!(harness.state().editor.project_editor.is_none());
    assert_eq!(harness.state().core().project().name, "Acme");
    assert_eq!(harness.state().settings().project, "Acme");
    let saved = harness.state().core().projects();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].corrections[0].to, "Univer Sheets");

    harness.state_mut().dispatch(AppAction::SessionStarted(1));
    harness
        .state_mut()
        .dispatch(AppAction::SpeechEventReceived(SpeechEvent {
            session: 1,
            sequence: 1,
            audio_range: 0..0,
            kind: SpeechEventKind::Final {
                utterance: 1,
                text: "open you never sheets".into(),
                confidence: None,
            },
        }));
    harness.run_steps(2);
    assert_eq!(
        harness.state().core().doc().committed(),
        "open Univer Sheets"
    );
}

#[test]
fn saved_projects_and_selection_are_restored_at_launch() {
    let mut store = MemoryStore::default();
    let mut acme = promptbox::core::Project::new("Acme");
    acme.vocabulary = vec!["Pydantic".into()];
    store.projects = vec![promptbox::core::Project::new("Default"), acme];
    store.settings.project = "Acme".into();
    let harness = harness_with(FakeClipboard::default(), store);
    assert_eq!(harness.state().core().project().name, "Acme");
    assert_eq!(
        harness.state().core().project().vocabulary,
        vec!["Pydantic"]
    );
}

fn quote_tool(review: bool) -> promptbox::ports::tools::ToolManifest {
    promptbox::ports::tools::ToolManifest {
        name: "save_quote".into(),
        description: "Save a quote".into(),
        parameters: serde_json::json!({"type": "object", "properties": {"quote": {"type": "string"}}}),
        command: vec!["true".into()],
        review,
        dir: std::path::PathBuf::new(),
    }
}

#[test]
fn slash_tool_in_the_ai_bar_runs_the_chosen_tool_with_the_prompt() {
    use egui::Key;
    use promptbox::ports::tools::{FakeToolRunner, ToolCall, ToolOutcome};
    let mut harness = harness();
    harness.state_mut().set_rewriter(Arc::new(FakeRewriter {
        reply: Ok(String::new()),
        tool: Some(ToolCall {
            name: "save_quote".into(),
            arguments: serde_json::json!({"quote": "Be kind."}),
        }),
    }));
    let runner = Arc::new(FakeToolRunner::new(Ok(ToolOutcome {
        message: "saved 1 quote".into(),
        replace_prompt: None,
    })));
    harness.state_mut().set_tool_runner(runner.clone());
    harness.state_mut().set_tools(vec![quote_tool(false)]);
    type_prompt(&mut harness, "Be kind. - someone");
    let input = harness.get_by_role_and_label(Role::TextInput, "AI");
    input.focus();
    input.type_text("/tool save that quote");
    harness.run_steps(2);
    harness.key_press(Key::Enter);
    wait_for_ai(&mut harness);
    wait_for_ai(&mut harness);
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "save_quote");
    assert_eq!(calls[0].1.prompt, "Be kind. - someone");
    assert_eq!(calls[0].1.arguments["quote"], "Be kind.");
    drop(calls);
    harness.run_steps(2);
    harness.get_by_label("save_quote: saved 1 quote");
    assert_eq!(
        harness.state().core().doc().committed(),
        "Be kind. - someone"
    );
}

#[test]
fn review_tools_wait_for_run_in_the_notification_strip() {
    use promptbox::core::AppAction;
    use promptbox::ports::tools::{FakeToolRunner, ToolCall, ToolOutcome};
    let mut harness = harness();
    harness.state_mut().set_rewriter(Arc::new(FakeRewriter {
        reply: Ok(String::new()),
        tool: Some(ToolCall {
            name: "save_quote".into(),
            arguments: serde_json::json!({}),
        }),
    }));
    let runner = Arc::new(FakeToolRunner::new(Ok(ToolOutcome::default())));
    harness.state_mut().set_tool_runner(runner.clone());
    harness.state_mut().set_tools(vec![quote_tool(true)]);
    type_prompt(&mut harness, "x");
    harness.state_mut().dispatch(AppAction::ToolRequest {
        request: "save it".into(),
    });
    wait_for_ai(&mut harness);
    harness.get_by_label("Run save_quote?");
    assert!(runner.calls.lock().unwrap().is_empty());
    harness.get_by_label("Run").click();
    wait_for_ai(&mut harness);
    harness.run_steps(2);
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
    harness.get_by_label("save_quote: done");
}

#[test]
fn settings_window_saves_api_key_and_enables_ai() {
    let mut harness = harness();
    harness.get_by_label("⚙").click();
    // The window's grid needs a few frames to settle before its widgets
    // stop moving.
    harness.run_steps(4);
    harness.state_mut().editor.settings_draft.openai_api_key = "sk-test".into();
    harness.get_by_label("Save").click();
    harness.run_steps(2);
    assert!(harness.state().ai_available());
    assert_eq!(harness.state().api_key_source(), "settings");
}

#[test]
fn settings_theme_toggle_applies_and_persists_immediately() {
    use promptbox::ports::history::ThemeChoice;
    let mut harness = harness();
    harness.get_by_label("⚙").click();
    // The window's grid needs a few frames to settle before its widgets
    // stop moving.
    harness.run_steps(4);
    harness.get_by_label("Dark").click();
    harness.run_steps(2);
    assert_eq!(harness.state().theme(), ThemeChoice::Dark, "no Save needed");
    assert_eq!(harness.ctx.theme(), egui::Theme::Dark);
}

#[test]
fn saved_theme_is_applied_at_launch() {
    use promptbox::ports::history::{Settings, ThemeChoice};
    let store = MemoryStore {
        settings: Settings {
            theme: ThemeChoice::Dark,
            ..Settings::default()
        },
        ..Default::default()
    };
    let mut harness = harness_with(FakeClipboard::default(), store);
    harness.run_steps(2);
    assert_eq!(harness.state().theme(), ThemeChoice::Dark);
    assert_eq!(harness.ctx.theme(), egui::Theme::Dark);
    // And the light override wins over a dark system too.
    let store = MemoryStore {
        settings: Settings {
            theme: ThemeChoice::Light,
            ..Settings::default()
        },
        ..Default::default()
    };
    let mut harness = harness_with(FakeClipboard::default(), store);
    harness.run_steps(2);
    assert_eq!(harness.ctx.theme(), egui::Theme::Light);
}

fn granted_typist() -> Box<dyn promptbox::ports::typist::Typist> {
    Box::new(FakeTypist {
        granted: true,
        ..Default::default()
    })
}

#[test]
fn send_from_our_own_window_copies_without_typing() {
    let mut harness = harness();
    harness.state_mut().set_typist(granted_typist());
    type_prompt(&mut harness, "hello");
    harness.get_by_label("Send →").click();
    harness.run_steps(2);
    harness.get_by_label("Prompt copied");
    assert_eq!(harness.state().core().doc().committed(), "");
}

#[test]
fn send_while_another_app_is_focused_pastes_and_submits() {
    let mut harness = harness();
    harness.state_mut().set_typist(granted_typist());
    type_prompt(&mut harness, "hello");
    harness.state_mut().set_window_focused(false);
    harness
        .state_mut()
        .dispatch(promptbox::core::AppAction::SendPrompt);
    harness.run_steps(2);
    harness.get_by_label("Prompt sent");
    assert_eq!(harness.state().core().doc().committed(), "");
}

#[test]
fn send_without_accessibility_keeps_the_prompt() {
    let mut harness = harness();
    harness.state_mut().set_typist(Box::new(FakeTypist {
        granted: false,
        fail_with: Some("Accessibility permission not granted".into()),
        ..Default::default()
    }));
    type_prompt(&mut harness, "hello");
    harness.state_mut().set_window_focused(false);
    harness
        .state_mut()
        .dispatch(promptbox::core::AppAction::SendPrompt);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "hello");
    harness.get_by_label(
        "Copied, but could not type into the app: Accessibility permission not granted. Prompt kept.",
    );
}

#[test]
fn draft_is_restored_on_startup() {
    let store = MemoryStore {
        draft: Some("unsent draft".into()),
        ..Default::default()
    };
    let harness = harness_with(FakeClipboard::default(), store);
    assert_eq!(harness.state().core().doc().committed(), "unsent draft");
    harness.get_by_label("Restored unsaved draft");
}

#[test]
fn a_long_error_keeps_the_top_bar_buttons_reachable() {
    use promptbox::core::AppAction;
    let mut harness = Harness::builder()
        .with_size(egui::vec2(300.0, 330.0))
        .build_eframe(|cc| {
            promptbox::ui::install_symbol_font(&cc.egui_ctx);
            PromptBoxApp::with_services(
                Box::new(FakeClipboard::default()),
                Box::new(MemoryStore::default()),
            )
        });
    harness.state_mut().dispatch(AppAction::EngineUnavailable(
        "Microphone error: Device disconnected while the stream was running, please reconnect"
            .into(),
    ));
    harness.run_steps(2);
    let listen = harness.get_by_label("Listen");
    let rect = listen.rect();
    assert!(
        rect.max.x <= 300.0,
        "Listen button pushed off screen: {rect:?}"
    );
    harness.get_by_label("Dismiss").click();
    harness.run_steps(2);
    harness.get_by_label("○ Idle");
}

#[test]
fn every_symbol_in_the_ui_has_a_glyph_with_the_fallback_font() {
    let ctx = egui::Context::default();
    promptbox::ui::install_symbol_font(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/ui.rs")).unwrap();
    // Only what the UI draws: the unit-test module holds emoji test data.
    let src = src.split("#[cfg(test)]").next().unwrap();
    let missing: String = src
        .chars()
        .filter(|c| !c.is_ascii() && !c.is_alphabetic() && *c != '\u{200d}')
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|&c| !ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::proportional(14.0), c)))
        .collect();
    let mut output = ctx.end_pass();
    output.textures_delta.clear();
    if std::path::Path::new("/System/Library/Fonts/Apple Symbols.ttf").exists() {
        assert_eq!(missing, "", "glyphs with no font: {missing}");
    }
}

// ---- embedding in a host ---------------------------------------------

#[test]
fn a_host_sink_takes_send_and_the_clipboard_is_left_alone() {
    // A clipboard that would fail proves Send never touched it.
    let clipboard = FakeClipboard {
        fail_with: Some("no clipboard here".into()),
        ..FakeClipboard::default()
    };
    let mut harness = harness_with(clipboard, MemoryStore::default());
    let sink = FakeSink::default();
    harness.state_mut().editor.set_sink(Box::new(sink.clone()));
    type_prompt(&mut harness, "fix the failing test");
    harness.get_by_label("Send →").click();
    harness.run_steps(2);
    harness.get_by_label("Prompt sent");
    assert_eq!(
        *sink.delivered.lock().unwrap(),
        vec!["fix the failing test".to_owned()]
    );
    assert_eq!(harness.state().core().doc().committed(), "");
    // Copy still goes to the clipboard, so here it fails and says so.
    type_prompt(&mut harness, "keep me");
    harness.get_by_label("Copy").click();
    harness.run_steps(2);
    harness.get_by_label_contains("no clipboard here");
    assert_eq!(harness.state().core().doc().committed(), "keep me");
}

#[test]
fn a_failing_host_keeps_the_prompt() {
    let mut harness = harness();
    let sink = FakeSink {
        fail_with: Some("session is not running".into()),
        ..FakeSink::default()
    };
    harness.state_mut().editor.set_sink(Box::new(sink));
    type_prompt(&mut harness, "hello");
    harness.get_by_label("Send →").click();
    harness.run_steps(2);
    harness.get_by_label_contains("session is not running");
    assert_eq!(harness.state().core().doc().committed(), "hello");
}

#[test]
fn a_host_supplied_key_enables_ai_and_wins_over_settings() {
    // The environment may hold a key of its own, so only the source is
    // asserted around the host's.
    let mut harness = harness();
    harness
        .state_mut()
        .editor
        .set_api_key(Some("sk-from-host".into()));
    assert!(harness.state().ai_available());
    assert_eq!(harness.state().api_key_source(), "host");
    harness.state_mut().editor.set_api_key(Some("   ".into()));
    assert_ne!(harness.state().api_key_source(), "host", "blank is no key");
}

#[test]
fn embedded_editors_hide_the_window_chrome_and_take_shortcuts_only_when_focused() {
    use egui::{Key, Modifiers};
    let mut harness = harness();
    harness.get_by_label("⚙");
    harness.get_by_label("Debug");
    harness.get_by_label("Project");
    harness.state_mut().editor.set_embedded(true);
    harness.run_steps(2);
    assert!(harness.query_by_label("⚙").is_none());
    assert!(harness.query_by_label("Debug").is_none());
    assert!(harness.query_by_label("Project").is_none());
    harness.get_by_label("CC");
    harness.get_by_label("Start listening");
    harness.get_by_label("Send →");

    // ⌘⇧K clears only while the prompt has focus: the host keeps its keys.
    type_prompt(&mut harness, "Keep this.");
    harness.state_mut().editor.set_text("Keep this.");
    harness.run_steps(2);
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::K);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "");
    harness.state_mut().editor.set_text("Still here.");
    harness.run_steps(2);
    // Focus leaves the editor (the host's widgets have it).
    let focused = harness_focus(&harness);
    harness.ctx.memory_mut(|m| m.surrender_focus(focused));
    harness.run_steps(2);
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::K);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "Still here.");
}

#[test]
fn compact_layout_is_the_prompt_and_one_row_with_the_rest_under_more() {
    let mut harness = harness();
    harness.state_mut().editor.set_embedded(true);
    harness.state_mut().editor.set_compact(true);
    harness.run_steps(2);

    // One row: status, listen, CC, Undo, Clear, Clean up, More, Send.
    let row: Vec<f32> = [
        "○ Idle",
        "Start listening",
        "CC",
        "Undo",
        "Clear",
        "Clean up",
        "More",
        "Send →",
    ]
    .iter()
    .map(|label| harness.get_by_label(label).rect().center().y)
    .collect();
    let (low, high) = row
        .iter()
        .fold((f32::MAX, f32::MIN), |(l, h), y| (l.min(*y), h.max(*y)));
    assert!(high - low < 6.0, "the controls share a row: {row:?}");
    // The row is under the prompt, in the same frame.
    let prompt = harness
        .get_by_role_and_label(Role::MultilineTextInput, "Prompt")
        .rect();
    assert!(prompt.bottom() <= low, "the row sits below the prompt");

    // Everything else is under More, and the AI row is not drawn.
    for hidden in ["Redo", "Delete sentence", "Copy", "Ask", "Commands"] {
        assert!(
            harness.query_by_label(hidden).is_none(),
            "{hidden} is shown"
        );
    }
    harness.get_by_label("More").click();
    harness.run_steps(2);
    harness.get_by_label("Redo");
    harness.get_by_label("Delete sentence");
    harness.get_by_label("Copy");
    harness.get_by_label("Commands");

    // Ask the AI brings the row back, above the row of controls, which
    // does not move.
    let bar = harness.get_by_label("Undo").rect().center().y;
    harness.get_by_label("Ask the AI").click();
    harness.run_steps(3);
    assert!(harness.state().editor.show_ai_row);
    let ask = harness.get_by_label("Ask").rect().center().y;
    assert!(ask < bar, "the AI row is above the controls");
    let after = harness.get_by_label("Undo").rect().center().y;
    assert!((after - bar).abs() < 0.5, "the controls stayed put");

    // Unticking it takes the row away again, with whatever was typed.
    harness.state_mut().editor.ai_instruction = "half an instruction".into();
    harness.run_steps(2);
    harness.get_by_label("More").click();
    harness.run_steps(2);
    harness.get_by_label("Ask the AI").click();
    harness.run_steps(3);
    assert!(!harness.state().editor.show_ai_row);
    assert!(harness.state().editor.ai_instruction.is_empty());
    assert!(harness.query_by_label("Ask").is_none());
}

#[test]
fn compact_layout_keeps_the_buttons_working() {
    let mut harness = harness();
    harness.state_mut().editor.set_embedded(true);
    harness.state_mut().editor.set_compact(true);
    harness.run_steps(2);
    type_prompt(&mut harness, "First. Second.");
    harness.get_by_label("More").click();
    harness.run_steps(2);
    harness.get_by_label("Delete sentence").click();
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "First.");
    harness.get_by_label("Undo").click();
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "First. Second.");
    harness.get_by_label("Clear").click();
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "");
}

#[test]
fn compact_layout_shows_the_toast_strip_only_while_it_has_a_line() {
    let mut harness = harness();
    harness.state_mut().editor.set_embedded(true);
    harness.state_mut().editor.set_compact(true);
    harness.run_steps(2);
    let idle = harness
        .get_by_role_and_label(Role::MultilineTextInput, "Prompt")
        .rect()
        .height();
    type_prompt(&mut harness, "Copy me.");
    harness.get_by_label("More").click();
    harness.run_steps(2);
    harness.get_by_label("Copy").click();
    harness.run_steps(3);
    let with_toast = harness
        .get_by_role_and_label(Role::MultilineTextInput, "Prompt")
        .rect()
        .height();
    assert!(
        with_toast < idle,
        "a toast takes a row from the prompt: {with_toast} against {idle}"
    );
    harness.get_by_label("Copied");
}

#[test]
fn compact_layout_keeps_the_controls_still_when_a_toast_shows() {
    let mut harness = harness();
    harness.state_mut().editor.set_embedded(true);
    harness.state_mut().editor.set_compact(true);
    harness.run_steps(2);
    type_prompt(&mut harness, "Gone.");
    let before = harness.get_by_label("Undo").rect();
    // Clear raises a toast; Undo must still be where the pointer is.
    harness.get_by_label("Clear").click();
    harness.run_steps(3);
    let after = harness.get_by_label("Undo").rect();
    assert_eq!(before, after, "the row of controls did not move");
    harness.get_by_label("Undo").click();
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "Gone.");
}

/// The id of whatever widget has focus, so a test can take it away.
fn harness_focus(harness: &Harness<'static, PromptBoxApp>) -> egui::Id {
    harness
        .ctx
        .memory(egui::Memory::focused)
        .expect("something has focus")
}

#[test]
fn set_text_replaces_the_prompt_in_one_undo_step() {
    let mut harness = harness();
    type_prompt(&mut harness, "typed by hand");
    harness.state_mut().editor.set_text("primed by the host");
    harness.run_steps(2);
    assert_eq!(
        harness.state().core().doc().committed(),
        "primed by the host"
    );
    harness
        .state_mut()
        .dispatch(promptbox::core::AppAction::Undo);
    harness.run_steps(2);
    assert_eq!(harness.state().core().doc().committed(), "typed by hand");
}

// ---- saving to a file ---------------------------------------------------

#[test]
fn save_asks_where_seeded_at_the_save_dir_and_keeps_the_prompt() {
    use egui::{Key, Modifiers};
    let mut harness = harness();
    assert!(
        harness.query_by_label("Save…").is_none(),
        "no saver, no button"
    );
    let saver = FakeSaver {
        choose: Some("/tmp/proj/notes/todo.md".into()),
        ..FakeSaver::default()
    };
    harness
        .state_mut()
        .editor
        .set_saver(Box::new(saver.clone()));
    harness
        .state_mut()
        .editor
        .set_save_dir(Some("/tmp/proj".into()));
    type_prompt(&mut harness, "- [ ] write the spec");
    harness.get_by_label("Save…").click();
    harness.run_steps(2);
    harness.get_by_label("Saved to todo.md");
    {
        let files = saver.saved.lock().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].seed, std::path::PathBuf::from("/tmp/proj"));
        assert_eq!(files[0].text, "- [ ] write the spec");
    }
    assert_eq!(
        harness.state().core().doc().committed(),
        "- [ ] write the spec",
        "saving keeps the prompt"
    );
    // ⌘S does the same.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run_steps(2);
    assert_eq!(saver.saved.lock().unwrap().len(), 2);
}

#[test]
fn a_cancelled_or_failed_save_says_so_and_keeps_the_prompt() {
    let mut harness = harness();
    harness
        .state_mut()
        .editor
        .set_saver(Box::new(FakeSaver::default()));
    type_prompt(&mut harness, "hello");
    harness.get_by_label("Save…").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label_contains("Saved to").is_none(),
        "cancel is silent"
    );
    let failing = FakeSaver {
        fail_with: Some("read-only volume".into()),
        ..FakeSaver::default()
    };
    harness.state_mut().editor.set_saver(Box::new(failing));
    harness.get_by_label("Save…").click();
    harness.run_steps(2);
    harness.get_by_label_contains("read-only volume");
    assert_eq!(harness.state().core().doc().committed(), "hello");
}
