pub mod app;
pub mod dashboard;
pub mod games;
pub mod rules;
pub mod settings;
pub mod stats;

use egui::{Align, Button, Color32, Frame, Label, Margin, RichText, Rounding, Stroke, TextEdit, Ui};
use gamefocus_core::models::{GameProfileMode, GameSource, ThemePreference, ThrottleAction};

use crate::theme::AppPalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Dashboard,
    Games,
    Rules,
    Stats,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardTableMode {
    Throttled,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardSortMode {
    Default,
    RamDesc,
    RamAsc,
    CpuDesc,
    CpuAsc,
    NameAsc,
    NameDesc,
    PidAsc,
    PidDesc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleFilterMode {
    All,
    Whitelist,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessPickerTarget {
    ManualGame,
    RuleProcess,
}

pub fn card_frame(palette: &AppPalette, padding_x: f32, padding_y: f32) -> Frame {
    Frame::none()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(padding_x, padding_y))
}

pub fn primary_button(palette: &AppPalette, text: &str) -> Button<'static> {
    Button::new(RichText::new(text).color(palette.accent_fg).strong())
        .fill(palette.accent)
        .stroke(Stroke::NONE)
        .rounding(Rounding::same(5.0))
        .min_size(egui::vec2(0.0, 28.0))
}

pub fn secondary_button(palette: &AppPalette, text: &str) -> Button<'static> {
    Button::new(RichText::new(text).color(palette.text_primary))
        .fill(palette.bg_control)
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .rounding(Rounding::same(5.0))
        .min_size(egui::vec2(0.0, 28.0))
}

pub fn small_action_button(palette: &AppPalette, text: &str) -> Button<'static> {
    Button::new(RichText::new(text).size(12.0).color(palette.text_primary))
        .fill(palette.bg_control)
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .rounding(Rounding::same(5.0))
        .min_size(egui::vec2(0.0, 22.0))
}

pub fn filter_chip(ui: &mut Ui, palette: &AppPalette, selected: bool, label: &str) -> bool {
    let btn = if selected {
        Button::new(
            RichText::new(label)
                .size(12.5)
                .strong()
                .color(palette.accent_fg),
        )
        .fill(palette.accent)
        .stroke(Stroke::new(1.0_f32, palette.accent))
        .rounding(Rounding::same(5.0))
        .min_size(egui::vec2(0.0, 26.0))
    } else {
        Button::new(RichText::new(label).size(12.5).color(palette.text_secondary))
            .fill(palette.bg_control)
            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
            .rounding(Rounding::same(5.0))
            .min_size(egui::vec2(0.0, 26.0))
    };
    ui.add(btn).clicked()
}

pub fn styled_text_edit<'a>(text: &'a mut String, hint: &'a str) -> TextEdit<'a> {
    TextEdit::singleline(text)
        .hint_text(hint)
        .vertical_align(Align::Center)
        .margin(Margin::symmetric(10.0, 5.0))
}

pub fn draw_kpi_card(ui: &mut Ui, palette: &AppPalette, title: &str, value: &str, outer_width: f32) {
    let inner_w = (outer_width - 30.0).max(60.0);
    card_frame(palette, 14.0, 12.0).show(ui, |ui| {
        ui.set_min_width(inner_w);
        ui.set_max_width(inner_w);
        ui.vertical(|ui| {
            ui.set_max_width(inner_w);
            ui.add(
                Label::new(
                    RichText::new(title)
                        .size(12.5)
                        .color(palette.text_secondary),
                )
                .truncate(),
            );
            ui.add_space(4.0);
            ui.add(
                Label::new(
                    RichText::new(value)
                        .size(21.0)
                        .strong()
                        .color(palette.text_strong),
                )
                .truncate(),
            );
        });
    });
}

pub fn paint_dot(ui: &mut Ui, radius: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(radius * 2.0, radius * 2.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

pub fn format_duration(total_seconds: i32) -> String {
    if total_seconds < 60 {
        return format!("{} с", total_seconds);
    }
    let mins = total_seconds / 60;
    if mins < 60 {
        return format!("{} мин", mins);
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if rem_mins > 0 {
        format!("{} ч {} мин", hours, rem_mins)
    } else {
        format!("{} ч", hours)
    }
}

pub fn default_action_label(action: ThrottleAction) -> &'static str {
    match action {
        ThrottleAction::BelowNormal => "Ниже обычного + EcoQoS",
        ThrottleAction::Idle => "Низкий (Idle) + EcoQoS",
        ThrottleAction::EcoQoSOnly => "Только EcoQoS",
        ThrottleAction::Ignore => "Не ограничивать (только по правилам)",
        ThrottleAction::Suspend => "Заморозить (Suspend)",
    }
}

pub fn rule_action_label(action: ThrottleAction) -> &'static str {
    match action {
        ThrottleAction::Ignore => "Белый список (не трогать)",
        ThrottleAction::EcoQoSOnly => "Только EcoQoS",
        ThrottleAction::BelowNormal => "Ниже обычного + EcoQoS",
        ThrottleAction::Idle => "Низкий (Idle) + EcoQoS",
        ThrottleAction::Suspend => "Заморозить (Suspend)",
    }
}

pub fn profile_label(mode: GameProfileMode) -> &'static str {
    match mode {
        GameProfileMode::Default => "Обычный",
        GameProfileMode::Competitive => "Максимальный",
        GameProfileMode::Relaxed => "Мягкий",
    }
}

pub fn theme_label(pref: ThemePreference) -> &'static str {
    match pref {
        ThemePreference::System => "Как в системе",
        ThemePreference::Dark => "Тёмная",
        ThemePreference::Light => "Светлая",
    }
}

pub fn source_label(src: GameSource) -> &'static str {
    match src {
        GameSource::Steam => "Steam",
        GameSource::Epic => "Epic",
        GameSource::GOG => "GOG",
        GameSource::Riot => "Riot",
        GameSource::Ubisoft => "Ubisoft",
        GameSource::BattleNet => "Battle.net",
        GameSource::EaApp => "EA App",
        GameSource::Xbox => "Xbox",
        GameSource::GameBar => "Game Bar",
        GameSource::DiscordDb => "Discord DB",
        GameSource::Direct3D => "Direct3D",
        GameSource::Manual => "Вручную",
    }
}
