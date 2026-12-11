//! egui rendering and input mapping. Reads core state, draws, and turns
//! interaction into [`AppAction`]s. No transcript semantics live here.

use std::ops::Range;

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Key, KeyboardShortcut, Modifiers, RichText, TextEdit, TextStyle, Ui};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::{Editor, Recognizer, Voice, WindowState};
use crate::core::{AppAction, SessionStatus};
use crate::ports::history::ThemeChoice;

const SEND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
const COPY_ALL: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C);
const TOGGLE_LISTEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
const REDO: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
const DELETE_SENTENCE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Backspace);
const DELETE_PARAGRAPH: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Backspace);
const NEW_PARAGRAPH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter);
const CLEAR: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::K);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);

/// What one draw of the editor works on: the editor, the voice runtime
/// (bound to this editor or not), and, for the standalone window, its
/// chrome. `listen` comes back set when the user asked to start (`true`)
/// or stop (`false`) listening; binding is the host's decision.
pub struct Frame<'a> {
    pub editor: &'a mut Editor,
    pub voice: &'a mut Voice,
    pub window: Option<&'a mut WindowState>,
    /// The runtime's dictation goes into this editor.
    pub bound: bool,
    pub listen: Option<bool>,
}

impl Frame<'_> {
    /// Listening into this editor right now.
    fn listening_here(&self) -> bool {
        self.bound && self.voice.is_live()
    }
}

pub fn draw(f: &mut Frame<'_>, ui: &mut Ui) {
    handle_shortcuts(f, ui);
    if f.editor.is_compact() {
        draw_compact(f, ui);
        commands_popup(f, ui);
        settings_window(f, ui);
        projects_window(f, ui);
        return;
    }
    egui::Panel::top(f.editor.id("top")).show(ui, |ui| top_bar(f, ui));
    // Outermost first: the notification strip sits below the buttons and
    // keeps its height whether or not a toast is showing, so nothing above
    // it reflows when one appears.
    egui::Panel::bottom(f.editor.id("notifications"))
        .exact_size(NOTIFICATION_STRIP_HEIGHT)
        .resizable(false)
        .show(ui, |ui| notification_strip(f, ui));
    egui::Panel::bottom(f.editor.id("bottom")).show(ui, |ui| bottom_bar(f, ui));
    egui::Panel::bottom(f.editor.id("ai-row")).show(ui, |ui| ai_row(f, ui));
    egui::CentralPanel::default().show(ui, |ui| editor(f, ui));
    commands_popup(f, ui);
    settings_window(f, ui);
    projects_window(f, ui);
}

/// The compact layout (`Editor::set_compact`): the prompt and one row of
/// controls in a single frame. The model download row, the toast strip
/// and the AI row each take a row only while they have something to
/// show, so an idle editor is the prompt and one row.
fn draw_compact(f: &mut Frame<'_>, ui: &mut Ui) {
    if !f.voice.model_present() {
        egui::Panel::top(f.editor.id("top")).show(ui, |ui| model_download_row(f, ui));
    }
    // Text in the AI box keeps its row: it must not vanish under the
    // cursor when the last character is deleted.
    if !f.editor.ai_instruction.is_empty() {
        f.editor.show_ai_row = true;
    }
    let fill = ui.visuals().text_edit_bg_color();
    let boxed = |margin: egui::Margin| egui::Frame::new().fill(fill).inner_margin(margin);
    // Outermost first: the row of controls is the bottom edge and never
    // moves, so a toast or the AI row appearing takes its height from the
    // prompt and not from under the pointer.
    egui::Panel::bottom(f.editor.id("compact-bar"))
        .show_separator_line(false)
        .frame(boxed(egui::Margin::symmetric(6, 4)))
        .show(ui, |ui| compact_bar(f, ui));
    if ai_row_wanted(f) {
        egui::Panel::bottom(f.editor.id("ai-row"))
            .frame(boxed(egui::Margin::symmetric(6, 2)))
            .show(ui, |ui| ai_row(f, ui));
    }
    if strip_has_content(f) {
        egui::Panel::bottom(f.editor.id("notifications"))
            .exact_size(NOTIFICATION_STRIP_HEIGHT)
            .resizable(false)
            .frame(boxed(egui::Margin::symmetric(6, 0)))
            .show(ui, |ui| notification_strip(f, ui));
    }
    // The frame is the prompt's own, so it carries the focus ring the
    // frameless field cannot; the stroke is always there, so focus does
    // not move the text.
    let focused = ui.memory(|m| m.has_focus(f.editor.id("prompt-editor")));
    let ring = if focused {
        ui.visuals().selection.stroke.color
    } else {
        fill
    };
    egui::CentralPanel::default()
        .frame(boxed(egui::Margin::symmetric(6, 4)).stroke(egui::Stroke::new(1.0, ring)))
        .show(ui, |ui| editor(f, ui));
}

/// Whether the toast strip has a line to show.
fn strip_has_content(f: &Frame<'_>) -> bool {
    f.editor.core().pending_tool().is_some() || f.editor.core().toast().is_some()
}

/// Whether the compact layout draws the AI row: asked for from More (or
/// latched on by text in it), or a dictated instruction is being
/// captured. A rewrite in flight does not show it: Clean up runs one
/// too, and the row of controls already has the spinner.
fn ai_row_wanted(f: &Frame<'_>) -> bool {
    f.editor.show_ai_row || f.editor.core().instruction_capture().is_some()
}

/// The compact layout's one row: status, listen and CC, then Undo, Clear
/// and Clean up, then More and Send. Wrapped, so a narrow host keeps
/// every control reachable.
fn compact_bar(f: &mut Frame<'_>, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        status_indicator(f, ui);
        // The row wraps, so the label is never shortened.
        listen_controls(f, ui, false);
        captions_toggle(f, ui);
        ui.separator();
        if ui.button("Undo").on_hover_text("⌘Z").clicked() {
            f.editor.dispatch(AppAction::Undo);
        }
        if ui.button("Clear").on_hover_text("⌘⇧K").clicked() {
            f.editor.dispatch(AppAction::ClearPrompt);
        }
        clean_up_button(f, ui);
        let busy = f.editor.core().is_busy();
        // Ids of their own: the widgets before these come and go (Dismiss,
        // the spinner), and a menu whose id moved would close.
        ui.push_id("more", |ui| {
            ui.menu_button("More", |ui| {
                if ui
                    .add_enabled(f.editor.core().doc().can_redo(), egui::Button::new("Redo"))
                    .on_hover_text("⌘⇧Z")
                    .clicked()
                {
                    f.editor.dispatch(AppAction::Redo);
                }
                if ui
                    .button("Delete sentence")
                    .on_hover_text("Remove the last sentence (⌘⌫). ⌘⇧⌫ removes the paragraph.")
                    .clicked()
                {
                    f.editor.dispatch(AppAction::DeleteSentence);
                }
                if f.editor.can_save()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Save…"))
                        .on_hover_text("Write the prompt to a file you pick; the prompt stays (⌘S)")
                        .clicked()
                {
                    f.editor.dispatch(AppAction::SavePrompt);
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Copy"))
                    .on_hover_text("Copy without clearing (⌘⇧C)")
                    .clicked()
                {
                    f.editor.dispatch(AppAction::CopyPrompt);
                }
                ui.separator();
                let mut ai = ai_row_wanted(f);
                if ui
                    .checkbox(&mut ai, "Ask the AI")
                    .on_hover_text(
                        "Show the row that sends an instruction, or /tool …, with the prompt",
                    )
                    .changed()
                {
                    f.editor.show_ai_row = ai;
                    if !ai {
                        f.editor.ai_instruction.clear();
                    }
                }
                let mut commands = f.editor.show_commands;
                if ui
                    .checkbox(&mut commands, "Commands")
                    .on_hover_text("Show the voice commands")
                    .changed()
                {
                    f.editor.show_commands = commands;
                }
            });
        });
        ui.push_id("send", |ui| send_button(f, ui));
    });
}

/// Editor for the project list. Everything is plain text, one entry per
/// line, and nothing is applied until Save.
fn projects_window(f: &mut Frame<'_>, ui: &mut Ui) {
    let app = &mut *f.editor;
    if app.project_editor.is_none() {
        return;
    }
    let mut open = true;
    let mut action = None;
    egui::Window::new("Projects")
        .id(app.id("projects-window"))
        .open(&mut open)
        .collapsible(false)
        .default_width(520.0)
        .show(ui.ctx(), |ui| {
            let name_id = app.id("project-name");
            let Some(editor) = app.project_editor.as_mut() else {
                return;
            };
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(140.0);
                    for i in 0..editor.drafts.len() {
                        let name = editor.drafts[i].name.trim();
                        let label = if name.is_empty() { "(unnamed)" } else { name };
                        if ui.selectable_label(editor.selected == i, label).clicked() {
                            editor.selected = i;
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("New").clicked() {
                            editor.add();
                        }
                        if ui
                            .add_enabled(editor.drafts.len() > 1, egui::Button::new("Delete"))
                            .clicked()
                        {
                            editor.remove_selected();
                        }
                    });
                });
                ui.separator();
                project_form(ui, &mut editor.drafts[editor.selected], name_id);
            });
            if let Some(err) = &editor.error {
                ui.colored_label(egui::Color32::from_rgb(0xd0, 0x40, 0x40), err);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    action = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    action = Some(false);
                }
            });
        });
    match action {
        Some(true) => {
            app.save_project_editor();
        }
        Some(false) => app.project_editor = None,
        None => {}
    }
    if !open {
        app.project_editor = None;
    }
}

/// The fields of one project in the editor.
fn project_form(ui: &mut Ui, draft: &mut crate::app::ProjectDraft, name_id: egui::Id) {
    ui.vertical(|ui| {
        ui.set_width(340.0);
        ui.horizontal(|ui| {
            let label = ui.label("Name");
            ui.add(
                TextEdit::singleline(&mut draft.name)
                    .id(name_id)
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(label.id);
        });
        field(
            ui,
            "Vocabulary",
            "Names the recognizer should expect, one per line.",
            &mut draft.vocabulary,
            "project-vocabulary",
        );
        field(
            ui,
            "Corrections",
            "heard words => Written Form, one per line. \
             Applied to new dictation, whole words, any case.",
            &mut draft.corrections,
            "project-corrections",
        );
        field(
            ui,
            "Glossary",
            "Term: what it means, one per line. Given to the AI.",
            &mut draft.glossary,
            "project-glossary",
        );
        field(
            ui,
            "AI context",
            "What the project is, conventions, what rewrites must keep.",
            &mut draft.context,
            "project-context",
        );
    });
}

/// A labelled multi-line box in the project editor.
fn field(ui: &mut Ui, label: &str, help: &str, text: &mut String, id: &str) {
    ui.add_space(4.0);
    let heading = ui.label(label).on_hover_text(help);
    ui.add(
        TextEdit::multiline(text)
            .id(egui::Id::unique(id))
            .hint_text(help)
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(heading.id);
}

/// The bundled egui fonts lack most of the symbols the UI uses (status
/// dots, level-meter bars, ⇧ and ⌫ in shortcut hints). Append a system font
/// that has them as the last fallback; when none is found the glyphs render
/// as boxes but everything still works.
pub fn install_symbol_font(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/Apple Symbols.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "C:\\Windows\\Fonts\\seguisym.ttf",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        log::warn!("no system symbol font found; some icons will show as boxes");
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "symbols".to_owned(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.push("symbols".to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

/// Instruction box under the prompt: whatever is typed here is sent to the
/// model together with the whole prompt, and the reply replaces the prompt.
fn ai_row(f: &mut Frame<'_>, ui: &mut Ui) {
    if let Some(cap) = f.editor.core().instruction_capture().cloned() {
        capture_row(&cap, ui);
        return;
    }
    ui.horizontal(|ui| {
        let busy = f.editor.core().ai_busy();
        let available = f.editor.ai_available();
        let hint = if available {
            "Ask the AI to change the prompt, or /tool … (Enter to send)"
        } else {
            "Set an OpenAI key in Settings to use AI"
        };
        let label = ui.label(RichText::new("AI").small().weak());
        let width = ui.available_width() - 60.0;
        let ai_id = f.editor.id("ai-instruction");
        let response = ui
            .add_enabled(
                !busy && available,
                TextEdit::singleline(&mut f.editor.ai_instruction)
                    .id(ai_id)
                    .hint_text(hint)
                    .desired_width(width),
            )
            .labelled_by(label.id);
        let submitted = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !busy;
        let clicked = ui
            .add_enabled(!busy && available, egui::Button::new("Ask"))
            .clicked();
        if (submitted || clicked) && !f.editor.ai_instruction.trim().is_empty() {
            let instruction = std::mem::take(&mut f.editor.ai_instruction);
            // "/tool …" routes to a registered tool instead of a rewrite.
            let action = match tool_request(&instruction) {
                Some(request) => AppAction::ToolRequest { request },
                None => AppAction::AiRewrite { instruction },
            };
            f.editor.dispatch(action);
        }
    });
}

/// The request after a leading `/tool`, if the text is one.
fn tool_request(text: &str) -> Option<String> {
    let t = text.trim();
    let rest = t
        .strip_prefix("/tool")
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))?;
    Some(rest.trim().to_owned())
}

/// The instruction box while "Zevro enhance" is dictating into it: the
/// spoken words in blue (the current hypothesis dimmed) where the typed
/// instruction would go, until "confirm" sends it or "abort" drops it.
fn capture_row(cap: &crate::core::InstructionCapture, ui: &mut Ui) {
    let blue = egui::Color32::from_rgb(0x3a, 0x8d, 0xde);
    ui.horizontal(|ui| {
        let tag = match cap.kind {
            crate::core::CaptureKind::Enhance => "AI",
            crate::core::CaptureKind::Tool => "Tool",
        };
        ui.label(RichText::new(tag).small().color(blue));
        egui::Frame::new()
            .fill(blue.gamma_multiply(0.15))
            .stroke(egui::Stroke::new(1.0, blue))
            .corner_radius(4.0)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.set_width(ui.available_width() - 8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if cap.text().is_empty() {
                        ui.label(
                            RichText::new("Say what the AI should do, then \"confirm\"…")
                                .color(blue)
                                .italics(),
                        );
                    } else {
                        if !cap.committed.is_empty() {
                            ui.label(RichText::new(&cap.committed).color(blue));
                        }
                        if !cap.partial.is_empty() {
                            let sep = if cap.committed.is_empty() { "" } else { " " };
                            ui.label(
                                RichText::new(format!("{sep}{}", cap.partial))
                                    .color(blue.gamma_multiply(0.6)),
                            );
                        }
                    }
                });
            });
    });
}

/// Registered tools, where they come from, and a Reload button.
fn tools_settings(f: &mut Frame<'_>, ui: &mut Ui) {
    let names: Vec<String> = f
        .editor
        .core()
        .tools()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    let summary = if names.is_empty() {
        "Tools: none registered".to_owned()
    } else {
        format!("Tools: {}", names.join(", "))
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new(summary).small().weak());
        if f.editor.tools_dir().is_some() && ui.small_button("Reload").clicked() {
            f.editor.reload_tools();
        }
    });
    if let Some(dir) = f.editor.tools_dir() {
        ui.label(
            RichText::new(format!("Folders with a tool.json in {}", dir.display()))
                .small()
                .weak(),
        );
    }
    for p in &f.editor.tool_problems {
        ui.label(RichText::new(p).small().color(ui.visuals().error_fg_color));
    }
}

/// The paste-into-app options for Send, with the Accessibility status.
fn send_settings(f: &mut Frame<'_>, ui: &mut Ui) {
    ui.vertical(|ui| {
        let mut on = f.editor.settings().type_on_send;
        if ui
            .checkbox(&mut on, "Paste into the focused app (⌘V)")
            .on_hover_text(
                "Only when another app is in front, e.g. after \"Zevro send\". \
                 From this window Send just copies.",
            )
            .changed()
        {
            f.editor.set_type_on_send(on);
        }
        let mut submit = f.editor.settings().submit_after_paste;
        if ui
            .add_enabled(
                on,
                egui::Checkbox::new(&mut submit, "Press Return afterwards"),
            )
            .changed()
        {
            f.editor.set_submit_after_paste(submit);
        }
        ui.horizontal(|ui| {
            if f.editor.typing_permission_granted() {
                ui.label(RichText::new("Accessibility: granted").weak().small());
            } else {
                ui.label(
                    RichText::new("Accessibility: not granted")
                        .color(ui.visuals().error_fg_color)
                        .small(),
                );
                if ui.small_button("Request…").clicked() {
                    f.editor.request_typing_permission();
                }
            }
        });
    });
}

/// Which screen the caption and preview overlays use; persists on change.
fn overlay_screen_picker(f: &mut Frame<'_>, ui: &mut Ui) {
    let current = f.editor.settings().overlay_screen.clone();
    let screens = crate::adapters::screens::screens();
    let shown = if current.is_empty() {
        "Same screen as Prompt Box".to_owned()
    } else if screens.iter().any(|s| s.name == current) {
        current.clone()
    } else {
        format!("{current} (not connected)")
    };
    let mut chosen = current.clone();
    egui::ComboBox::from_id_salt(f.editor.id("overlay-screen"))
        .selected_text(shown)
        .width(240.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut chosen, String::new(), "Same screen as Prompt Box");
            for s in &screens {
                ui.selectable_value(&mut chosen, s.name.clone(), &s.name);
            }
        });
    if chosen != current {
        f.editor.update_settings(|s| s.overlay_screen = chosen);
    }
}

/// Whether the whole-prompt preview opens by itself while listening.
fn auto_preview_toggle(f: &mut Frame<'_>, ui: &mut Ui) {
    let mut auto = f.editor.settings().auto_preview;
    if ui
        .checkbox(&mut auto, "Open while listening")
        .on_hover_text(
            "Show the whole-prompt preview whenever listening is on; \
             \"Zevro preview\" still toggles it by hand",
        )
        .changed()
    {
        f.editor.update_settings(|s| s.auto_preview = auto);
    }
}

fn settings_window(f: &mut Frame<'_>, ui: &mut Ui) {
    if !f.editor.show_settings {
        return;
    }
    let mut open = true;
    let mut save = false;
    let mut open_projects = false;
    egui::Window::new("Settings")
        .id(f.editor.id("settings-window"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(380.0)
        .show(ui.ctx(), |ui| {
            egui::Grid::new(f.editor.id("settings-grid"))
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("OpenAI API key");
                    ui.add(
                        TextEdit::singleline(&mut f.editor.settings_draft.openai_api_key)
                            .password(true)
                            .hint_text("sk-…")
                            .desired_width(240.0),
                    );
                    ui.end_row();
                    ui.label("Model");
                    ui.add(
                        TextEdit::singleline(&mut f.editor.settings_draft.openai_model)
                            .hint_text(crate::adapters::openai::DEFAULT_MODEL)
                            .desired_width(240.0),
                    );
                    ui.end_row();
                    ui.label("Trigger word");
                    ui.add(
                        TextEdit::singleline(&mut f.editor.settings_draft.trigger)
                            .hint_text(crate::core::commands::DEFAULT_TRIGGER)
                            .desired_width(240.0),
                    );
                    ui.end_row();
                    ui.label("Send");
                    send_settings(f, ui);
                    ui.end_row();
                    ui.label("Overlays on");
                    overlay_screen_picker(f, ui);
                    ui.end_row();
                    ui.label("Preview");
                    auto_preview_toggle(f, ui);
                    ui.end_row();
                    ui.label("Appearance");
                    ui.horizontal(|ui| {
                        let mut choice = f.editor.theme();
                        for (value, label) in [
                            (ThemeChoice::Auto, "Auto"),
                            (ThemeChoice::Light, "Light"),
                            (ThemeChoice::Dark, "Dark"),
                        ] {
                            ui.selectable_value(&mut choice, value, label);
                        }
                        if choice != f.editor.theme() {
                            f.editor.set_theme(ui.ctx(), choice);
                        }
                    });
                    ui.end_row();
                });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Key in use: {}", f.editor.api_key_source()))
                    .weak()
                    .small(),
            );
            let (p, c) = f.editor.core().ai_tokens();
            ui.label(
                RichText::new(format!(
                    "AI tokens this session: {p} prompt, {c} completion"
                ))
                .weak()
                .small(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    save = true;
                }
                if ui.button("Projects…").clicked() {
                    open_projects = true;
                }
            });
            ui.add_space(6.0);
            tools_settings(f, ui);
        });
    if save {
        f.editor.save_settings_draft();
    }
    if open_projects {
        f.editor.open_project_editor();
    }
    f.editor.show_settings = open;
}

/// Floating list of voice commands, built from the parser's grammar.
fn commands_popup(f: &mut Frame<'_>, ui: &mut Ui) {
    if !f.editor.show_commands {
        return;
    }
    let mut trigger = f.editor.core().trigger().to_owned();
    if let Some(first) = trigger.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    let mut open = true;
    egui::Window::new("Voice commands")
        .id(f.editor.id("commands-window"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(360.0)
        .show(ui.ctx(), |ui| {
            ui.label(format!(
                "Say \"{trigger}\" then a command, at the end of a sentence or on its own. \
                 Whole-command utterances ignore any garbled tail. \
                 Say \"abort\" after the trigger to cancel a command before it runs."
            ));
            ui.add_space(6.0);
            egui::Grid::new(f.editor.id("commands-grid"))
                .num_columns(2)
                .spacing([18.0, 4.0])
                .striped(true)
                .show(ui, |ui| {
                    for entry in crate::core::commands::help_entries() {
                        let phrases = entry
                            .phrases
                            .iter()
                            .map(|p| format!("{trigger} {p}"))
                            .collect::<Vec<_>>()
                            .join("  /  ");
                        ui.label(RichText::new(phrases).monospace());
                        ui.label(entry.command.description());
                        ui.end_row();
                    }
                });
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Small slips are tolerated (\"sand\" for send, \"Zebro\" for the trigger).",
                )
                .weak()
                .small(),
            );
        });
    f.editor.show_commands = open;
}

/// The shortcuts, consumed before the text box sees them so the document's
/// single history owns undo/redo rather than egui's internal one. Order
/// matters: more modifiers first so ⌘⇧Z is not eaten by ⌘Z.
type Binding = (&'static KeyboardShortcut, fn() -> AppAction);
const BINDINGS: &[Binding] = &[
    (&REDO, || AppAction::Redo),
    (&UNDO, || AppAction::Undo),
    (&DELETE_PARAGRAPH, || AppAction::DeleteParagraph),
    (&DELETE_SENTENCE, || AppAction::DeleteSentence),
    (&CLEAR, || AppAction::ClearPrompt),
    (&COPY_ALL, || AppAction::CopyPrompt),
    (&SAVE, || AppAction::SavePrompt),
    (&SEND, || AppAction::SendPrompt),
    (&NEW_PARAGRAPH, || AppAction::NewParagraph),
];

fn handle_shortcuts(f: &mut Frame<'_>, ui: &mut Ui) {
    // Embedded, the host owns the keyboard except while the prompt or
    // the AI box has focus; standalone, the window is ours.
    if f.editor.is_embedded() {
        let prompt = f.editor.id("prompt-editor");
        let ai = f.editor.id("ai-instruction");
        let focused = ui.memory(|m| m.has_focus(prompt) || m.has_focus(ai));
        if !focused {
            return;
        }
    }
    let mut actions = Vec::new();
    let toggle = ui.input_mut(|i| {
        for (shortcut, make) in BINDINGS {
            if i.consume_shortcut(shortcut) {
                actions.push(make());
            }
        }
        i.consume_shortcut(&TOGGLE_LISTEN)
    });
    for action in actions {
        f.editor.dispatch(action);
    }
    if toggle {
        f.listen = Some(!f.listening_here());
    }
}

/// Height of the always-present toast strip at the bottom of the window.
const NOTIFICATION_STRIP_HEIGHT: f32 = 22.0;

fn notification_strip(f: &mut Frame<'_>, ui: &mut Ui) {
    ui.horizontal_centered(|ui| {
        if let Some(pending) = f.editor.core().pending_tool() {
            let text = format!("Run {}?", crate::core::describe_call(&pending.call));
            ui.label(RichText::new(&text).small()).on_hover_text(&text);
            if ui.small_button("Run").clicked() {
                f.editor.dispatch(AppAction::RunPendingTool);
            }
            if ui.small_button("Cancel").clicked() {
                f.editor.dispatch(AppAction::CancelPendingTool);
            }
            return;
        }
        if let Some(toast) = f.editor.core().toast() {
            let mut text = RichText::new(&toast.text).small();
            if toast.is_error {
                text = text.color(ui.visuals().error_fg_color);
            }
            ui.label(text).on_hover_text(&toast.text);
        }
    });
}

/// Below this width the top bar drops the project picker and Debug menu
/// so the window can shrink to a corner-sized note.
const COMPACT_WIDTH: f32 = 460.0;

fn top_bar(f: &mut Frame<'_>, ui: &mut Ui) {
    let compact = ui.available_width() < COMPACT_WIDTH;
    // Right-side controls are laid out first so they always fit; the
    // status and project picker get whatever width is left and truncate.
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            window_controls(f, ui, compact);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                status_indicator(f, ui);
                if !compact && !f.editor.is_embedded() {
                    project_picker(f, ui);
                }
            });
        });
    });
    if !f.voice.model_present() {
        model_download_row(f, ui);
    }
}

fn project_picker(f: &mut Frame<'_>, ui: &mut Ui) {
    ui.separator();
    let heading = ui.label("Project");
    let selected = f.editor.core().selected_project();
    let names: Vec<String> = f
        .editor
        .core()
        .projects()
        .iter()
        .map(|p| p.name.clone())
        .collect();
    let mut choice = selected;
    egui::ComboBox::from_id_salt(f.editor.id("project"))
        .selected_text(&names[selected])
        .show_ui(ui, |ui| {
            for (i, name) in names.iter().enumerate() {
                ui.selectable_value(&mut choice, i, name);
            }
        })
        .response
        .labelled_by(heading.id);
    if choice != selected {
        f.editor.dispatch(AppAction::SelectProject(choice));
    }
    if ui
        .selectable_label(f.editor.project_editor.is_some(), "Edit")
        .on_hover_text("Edit projects: vocabulary, corrections, glossary, AI context")
        .clicked()
    {
        if f.editor.project_editor.is_some() {
            f.editor.project_editor = None;
        } else {
            f.editor.open_project_editor();
        }
    }
}

/// Settings, Pin, CC, Dock, Debug, and Listen/Stop, right-aligned.
fn window_controls(f: &mut Frame<'_>, ui: &mut Ui, compact: bool) {
    if !f.editor.is_embedded()
        && ui
            .selectable_label(f.editor.show_settings, "⚙")
            .on_hover_text("Settings: OpenAI key, model, trigger word")
            .clicked()
    {
        f.editor.show_settings = !f.editor.show_settings;
    }
    if let Some(window) = f.window.as_deref_mut() {
        let mut pinned = f.editor.settings().always_on_top;
        if ui
            .toggle_value(&mut pinned, "Pin")
            .on_hover_text("Pin: keep this window above others")
            .changed()
        {
            window.set_always_on_top(ui.ctx(), f.editor, pinned);
        }
    }
    captions_toggle(f, ui);
    if let Some(window) = f.window.as_deref_mut()
        && ui
            .button("Dock")
            .on_hover_text("Dock: shrink and move to the next screen corner")
            .clicked()
    {
        window.dock_next_corner(ui.ctx());
    }
    if compact || f.editor.is_embedded() {
        listen_controls(f, ui, compact);
        return;
    }
    ui.menu_button("Debug", |ui| {
        if f.voice.is_demo_running() {
            if ui.button("Stop demo").clicked() {
                let actions = f.voice.stop_demo();
                f.editor.apply(actions);
            }
        } else {
            if ui.button("Demo dictation").clicked() {
                let actions = f.voice.start_demo(false);
                f.editor.apply(actions);
            }
            if ui.button("Demo with gap").clicked() {
                let actions = f.voice.start_demo(true);
                f.editor.apply(actions);
            }
        }
    });
    listen_controls(f, ui, false);
}

fn captions_toggle(f: &mut Frame<'_>, ui: &mut Ui) {
    let mut captions = f.voice.captions_enabled();
    if ui
        .toggle_value(&mut captions, "CC")
        .on_hover_text("Captions: show what you are saying at the bottom of the screen")
        .changed()
    {
        f.voice.set_captions_enabled(captions);
        f.editor.update_settings(|s| s.captions = captions);
    }
}

fn listen_controls(f: &mut Frame<'_>, ui: &mut Ui, compact: bool) {
    let loading = matches!(f.voice.recognizer(), Recognizer::Loading(_));
    let finishing = *f.editor.core().status() == SessionStatus::Finishing;
    if f.listening_here() {
        if ui
            .add_enabled(!finishing, egui::Button::new("Stop"))
            .on_hover_text("Stop listening (⌘L)")
            .clicked()
        {
            f.listen = Some(false);
        }
    } else {
        let label = match (loading, compact) {
            (true, true) => "Loading…",
            (true, false) => "Loading model…",
            (false, true) => "Listen",
            (false, false) => "Start listening",
        };
        if ui
            .add_enabled(
                !loading && !f.voice.is_demo_running(),
                egui::Button::new(label),
            )
            .on_hover_text("Start listening (⌘L)")
            .clicked()
        {
            f.listen = Some(true);
        }
    }
}

fn model_download_row(f: &mut Frame<'_>, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if let Some(d) = f.voice.download() {
            let (done, total) = d.progress();
            let mb = |b: u64| b as f32 / 1_048_576.0;
            let frac = if total > 0 {
                done as f32 / total as f32
            } else {
                0.0
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_width(240.0)
                    .text(format!(
                        "Downloading base.en… {:.0} / {:.0} MB",
                        mb(done),
                        mb(total)
                    )),
            );
        } else {
            ui.label(RichText::new("No speech model yet.").weak());
            if ui.button("Download base.en (148 MB)").clicked() {
                f.voice.start_download();
            }
            ui.label(
                RichText::new(format!("→ {}", f.voice.model_path().display()))
                    .weak()
                    .small(),
            );
        }
    });
}

/// Five-bar level meter from the latest microphone level.
fn level_meter(ui: &mut Ui, level_db: f32, active: bool) {
    let bars = 5;
    let lit = if active {
        (((level_db + 60.0) / 50.0).clamp(0.0, 1.0) * bars as f32).round() as usize
    } else {
        0
    };
    let s: String = (0..bars).map(|i| if i < lit { '▮' } else { '▯' }).collect();
    let color = if active {
        egui::Color32::from_rgb(0x2e, 0xb8, 0x5c)
    } else {
        ui.visuals().weak_text_color()
    };
    ui.label(RichText::new(s).color(color).monospace());
}

fn status_indicator(f: &mut Frame<'_>, ui: &mut Ui) {
    let (icon, text, color, ack) = match f.editor.core().status() {
        SessionStatus::Idle => (
            "○",
            "Idle".to_owned(),
            ui.visuals().weak_text_color(),
            false,
        ),
        SessionStatus::Listening => (
            "●",
            "Listening".to_owned(),
            egui::Color32::from_rgb(0x2e, 0xb8, 0x5c),
            false,
        ),
        SessionStatus::Finishing => (
            "◐",
            "Finishing…".to_owned(),
            egui::Color32::from_rgb(0x2e, 0xb8, 0x5c),
            false,
        ),
        SessionStatus::Degraded(why) => (
            "▲",
            format!("Degraded: {why}"),
            egui::Color32::from_rgb(0xe0, 0xa0, 0x20),
            true,
        ),
        SessionStatus::Error(why) => (
            "×",
            format!("Error: {why}"),
            ui.visuals().error_fg_color,
            true,
        ),
    };
    // A long error must not push the rest of the bar off screen: cap the
    // label, show the full message on hover, and keep Dismiss next to it.
    let reserved = if ack { 110.0 } else { 60.0 };
    let max = (ui.available_width() - reserved).clamp(60.0, 260.0);
    ui.scope(|ui| {
        ui.set_max_width(max);
        ui.add(egui::Label::new(RichText::new(format!("{icon} {text}")).color(color)).truncate())
            .on_hover_text(&text);
    });
    if ack && ui.small_button("Dismiss").clicked() {
        f.editor.dispatch(AppAction::AcknowledgeStatus);
    }
    level_meter(ui, f.editor.core().audio_level_db(), f.listening_here());
}

fn bottom_bar(f: &mut Frame<'_>, ui: &mut Ui) {
    // Wrapped so a narrow docked window keeps every button reachable.
    ui.horizontal_wrapped(|ui| {
        if ui.button("Undo").on_hover_text("⌘Z").clicked() {
            f.editor.dispatch(AppAction::Undo);
        }
        if ui
            .add_enabled(f.editor.core().doc().can_redo(), egui::Button::new("Redo"))
            .on_hover_text("⌘⇧Z")
            .clicked()
        {
            f.editor.dispatch(AppAction::Redo);
        }
        if ui
            .button("Delete sentence")
            .on_hover_text("Remove the last sentence (⌘⌫). ⌘⇧⌫ removes the paragraph.")
            .clicked()
        {
            f.editor.dispatch(AppAction::DeleteSentence);
        }
        if ui.button("Clear").on_hover_text("⌘⇧K").clicked() {
            f.editor.dispatch(AppAction::ClearPrompt);
        }
        let busy = f.editor.core().is_busy();
        clean_up_button(f, ui);
        if f.editor.can_save()
            && ui
                .add_enabled(!busy, egui::Button::new("Save…"))
                .on_hover_text("Write the prompt to a file you pick; the prompt stays (⌘S)")
                .clicked()
        {
            f.editor.dispatch(AppAction::SavePrompt);
        }
        if ui
            .add_enabled(!busy, egui::Button::new("Copy"))
            .on_hover_text("Copy without clearing (⌘⇧C)")
            .clicked()
        {
            f.editor.dispatch(AppAction::CopyPrompt);
        }
        send_button(f, ui);
        if ui
            .selectable_label(f.editor.show_commands, "Commands")
            .on_hover_text("Show the voice commands")
            .clicked()
        {
            f.editor.show_commands = !f.editor.show_commands;
        }
    });
}

/// Clean up, with the spinner and its line while the AI is at work.
fn clean_up_button(f: &mut Frame<'_>, ui: &mut Ui) {
    let ai_busy = f.editor.core().ai_busy();
    if ui
        .add_enabled(
            !ai_busy && f.editor.ai_available(),
            egui::Button::new("Clean up"),
        )
        .on_hover_text("AI: fix recognition errors and punctuation, remove filler (undoable)")
        .clicked()
    {
        f.editor.dispatch(AppAction::AiCleanUp);
    }
    if ai_busy {
        ui.spinner();
        ui.label(RichText::new("AI is rewriting…").weak());
    }
}

fn send_button(f: &mut Frame<'_>, ui: &mut Ui) {
    let busy = f.editor.core().is_busy();
    let send_hint = match f.editor.core().delivery() {
        crate::core::Delivery::Clipboard => "Copy to clipboard and clear (⌘Return)",
        crate::core::Delivery::Host => "Send and clear (⌘Return)",
    };
    if ui
        .add_enabled(!busy, egui::Button::new("Send →"))
        .on_hover_text(send_hint)
        .clicked()
    {
        f.editor.dispatch(AppAction::SendPrompt);
    }
}

fn editor(f: &mut Frame<'_>, ui: &mut Ui) {
    let compact = f.editor.is_compact();
    let rendered = f.editor.core().doc().rendered();
    let provisional = f.editor.core().doc().provisional_range();
    let pending_command = f.editor.core().pending_command_range();
    let mut text = rendered.clone();

    // The document owns the cursor. When it moved for a non-typing reason
    // (a dictated sentence committed, undo, draft restore), push it into
    // egui's text state; otherwise egui's stale click position would be
    // read back below and every later utterance would anchor there.
    let editor_id = f.editor.id("prompt-editor");
    let synced_key = f.editor.id("prompt-editor-synced-cursor");
    let doc_cursor = f.editor.core().doc().cursor();
    let last_synced: Option<usize> = ui.data(|d| d.get_temp(synced_key));
    if last_synced != Some(doc_cursor) {
        let mut state = TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
        let ci = char_index(&rendered, doc_cursor);
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(ci))));
        TextEdit::store_state(ui.ctx(), editor_id, state);
        ui.data_mut(|d| d.insert_temp(synced_key, doc_cursor));
    }

    let normal = ui.visuals().text_color();
    let dim = ui.visuals().weak_text_color();
    let accent = egui::Color32::from_rgb(0xe0, 0xa0, 0x20);
    let font = TextStyle::Body.resolve(ui.style());
    let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
        let s = buf.as_str();
        let mut job = LayoutJob::default();
        let fmt = |color| TextFormat {
            font_id: font.clone(),
            color,
            ..Default::default()
        };
        let valid = |r: &Range<usize>| {
            r.start <= r.end
                && r.end <= s.len()
                && s.is_char_boundary(r.start)
                && s.is_char_boundary(r.end)
        };
        match &provisional {
            Some(r) if valid(r) => {
                job.append(&s[..r.start], 0.0, fmt(normal));
                match &pending_command {
                    Some(c) if valid(c) && c.start >= r.start && c.end <= r.end => {
                        job.append(&s[r.start..c.start], 0.0, fmt(dim));
                        job.append(&s[c.start..c.end], 0.0, fmt(accent));
                        job.append(&s[c.end..r.end], 0.0, fmt(dim));
                    }
                    _ => job.append(&s[r.start..r.end], 0.0, fmt(dim)),
                }
                job.append(&s[r.end..], 0.0, fmt(normal));
            }
            _ => job.append(s, 0.0, fmt(normal)),
        }
        job.wrap.max_width = wrap_width;
        ui.fonts_mut(|f| f.layout_job(job))
    };

    // A long prompt outgrows the window: scroll it, and let the editor fill
    // the panel so clicking anywhere below the text still focuses it.
    // egui keeps the cursor in view inside a scroll area, so dictation
    // landing at the end scrolls down with it.
    let output = egui::ScrollArea::vertical()
        .id_salt(f.editor.id("editor-scroll"))
        .auto_shrink(false)
        .show(ui, |ui| {
            let mut edit = TextEdit::multiline(&mut text)
                .id(editor_id)
                .hint_text("Speak or type your prompt…")
                .desired_width(f32::INFINITY)
                .min_size(ui.available_size())
                .layouter(&mut layouter);
            if compact {
                // The panel around it is the frame, shared with the row
                // of controls; and a short host may show a single line.
                edit = edit.frame(egui::Frame::NONE).desired_rows(1);
            }
            edit.show(ui)
        })
        .inner;
    // The field has no visible label (it would cost a row), only an
    // accessible name.
    let response = output.response.response.clone();
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label("Prompt"));

    if text != rendered {
        let (range, replacement) = diff_edit(&rendered, &text);
        f.editor.dispatch(AppAction::ReplaceText {
            range,
            text: replacement,
        });
    } else if response.has_focus()
        && let Some(cursor) = output.cursor_range.and_then(|r| r.single())
    {
        let byte = byte_offset(&text, cursor.index.0);
        if byte != doc_cursor {
            f.editor.dispatch(AppAction::CursorMoved(byte));
            ui.data_mut(|d| d.insert_temp(synced_key, byte));
        }
    }
}

/// Number of chars before byte offset `byte` (clamped to the end).
fn char_index(s: &str, byte: usize) -> usize {
    s[..byte.min(s.len())].chars().count()
}

/// Byte offset of the `char_index`-th char (clamped to the end).
fn byte_offset(s: &str, char_index: usize) -> usize {
    s.char_indices().nth(char_index).map_or(s.len(), |(b, _)| b)
}

/// Turns a before/after pair into one range replacement on `old`, with the
/// range snapped outward to grapheme boundaries of `old`.
fn diff_edit(old: &str, new: &str) -> (Range<usize>, String) {
    let prefix = old
        .char_indices()
        .zip(new.char_indices())
        .take_while(|((_, a), (_, b))| a == b)
        .last()
        .map_or(0, |((i, c), _)| i + c.len_utf8());
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old[old.len() - max_suffix..]
        .char_indices()
        .rev()
        .zip(new[new.len() - max_suffix..].char_indices().rev())
        .take_while(|((_, a), (_, b))| a == b)
        .count();
    let suffix_bytes = old[old.len() - max_suffix..]
        .chars()
        .rev()
        .take(suffix)
        .map(char::len_utf8)
        .sum::<usize>();

    // The prefix/suffix bytes are identical in both strings, so a boundary
    // snap computed on either string is valid for both. Take the wider one:
    // a combining mark typed after "e" is mid-grapheme only in `new`.
    let head_extra = (prefix - snap_down(old, prefix)).max(prefix - snap_down(new, prefix));
    let old_tail = old.len() - suffix_bytes;
    let new_tail = new.len() - suffix_bytes;
    let tail_extra = (snap_up(old, old_tail) - old_tail).max(snap_up(new, new_tail) - new_tail);
    let start = prefix - head_extra;
    let end = old_tail + tail_extra;
    let replacement = new[start..new_tail + tail_extra].to_owned();
    (start..end, replacement)
}

/// Largest grapheme boundary of `s` at or below `pos`.
fn snap_down(s: &str, pos: usize) -> usize {
    s.grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([s.len()])
        .take_while(|&i| i <= pos)
        .last()
        .unwrap_or(0)
}

/// Smallest grapheme boundary of `s` at or above `pos`.
fn snap_up(s: &str, pos: usize) -> usize {
    s.grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([s.len()])
        .find(|&i| i >= pos)
        .unwrap_or(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_detects_insert_delete_and_replace() {
        assert_eq!(diff_edit("", "abc"), (0..0, "abc".into()));
        assert_eq!(diff_edit("abc", "abXc"), (2..2, "X".into()));
        assert_eq!(diff_edit("abc", "ac"), (1..2, String::new()));
        assert_eq!(
            diff_edit("hello world", "hello there"),
            (6..11, "there".into())
        );
        assert_eq!(diff_edit("aaa", "aa"), (2..3, String::new()));
        assert_eq!(diff_edit("abc", "abc"), (3..3, String::new()));
    }

    #[test]
    fn diff_snaps_to_grapheme_boundaries() {
        // Adding a combining accent after "e": the change lands mid-grapheme
        // in the new string but must cover the whole "e" in the old one.
        let (range, rep) = diff_edit("cafe!", "cafe\u{301}!");
        assert_eq!(range, 3..4);
        assert_eq!(rep, "e\u{301}");
        let (range, rep) = diff_edit("a👨‍👩‍👧b", "ab");
        assert_eq!(range, 1..19);
        assert_eq!(rep, "");
    }

    #[test]
    fn byte_offset_handles_multibyte() {
        assert_eq!(byte_offset("héllo", 2), 3);
        assert_eq!(byte_offset("hi", 10), 2);
        assert_eq!(char_index("héllo", 3), 2);
        assert_eq!(char_index("hi", 10), 2);
    }
}
