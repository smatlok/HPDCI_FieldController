use eframe::egui;

pub fn copy_shortcut(ui: &egui::Ui) -> bool {
    let focused = ui.memory(|memory| memory.focused());
    !focused.is_some_and(|id| egui::TextEdit::load_state(ui.ctx(), id).is_some())
        && ui.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy))
                || input.modifiers.command && input.key_pressed(egui::Key::C)
        })
}
