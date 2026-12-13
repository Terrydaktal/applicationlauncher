use eframe::egui;

pub(crate) mod foreground;
mod selection;
mod tree;
mod updates;

const PROCESS_TREE_INDENT: f32 = 12.0;
pub(crate) const INFO_POPUP_MARGIN: i8 = 16;
use std::sync::mpsc::Sender;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::models::{
    InfoFieldScope, InfoPopupData, InfoPopupRow, InfoUpdateTarget, PopupEvent, ProcessIdentity,
};

pub(crate) fn process_info_section_id(
    window: impl std::hash::Hash,
    identity: ProcessIdentity,
) -> egui::Id {
    egui::Id::new(("process-info-section", window, identity))
}

pub(crate) fn process_info_section_is_open(
    ctx: &egui::Context,
    id: egui::Id,
    default_open: bool,
) -> bool {
    egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, default_open)
        .is_open()
}

pub(crate) fn installation_badge(value: &str) -> Option<&str> {
    let value = value.trim();
    let badge = match value.strip_prefix('[') {
        Some(value) => value.split_once(']')?.0,
        None => value,
    };
    if badge.len() != 3 || !badge.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return None;
    }
    Some(match badge {
        "FKM" => "FRK",
        "DVM" => "DEV",
        "CLX" => "CLO",
        "OPX" => "OPT",
        "SCU" => "USC",
        "BIU" => "UBI",
        "NPT" => "NUT",
        "UVT" => "UUT",
        "CAT" => "CUT",
        _ => badge,
    })
}

fn installation_type_color(value: &str) -> Option<egui::Color32> {
    let badge = installation_badge(value)?;
    Some(installation_palette_color(badge).unwrap_or(egui::Color32::from_rgb(180, 180, 180)))
}

fn installation_palette_color(badge: &str) -> Option<egui::Color32> {
    let muted = |red, green, blue| {
        let channel = |value: u8| ((2 * u16::from(value) + 3 * 144) / 5) as u8;
        egui::Color32::from_rgb(channel(red), channel(green), channel(blue))
    };
    // Mirror progs/src/labels.rs::badge_color after normalizing legacy aliases.
    Some(match badge {
        "PEP" | "PET" | "PEL" => egui::Color32::from_rgb(34, 224, 94),
        "PSP" | "PPT" => egui::Color32::from_rgb(16, 185, 129),
        "PDP" | "PDT" | "PDL" => muted(16, 185, 129),
        "AEP" | "ASP" | "AET" | "AEL" | "APT" => egui::Color32::from_rgb(217, 70, 239),
        "ADP" | "ADT" | "ADL" => muted(217, 70, 239),
        "CEP" | "CET" | "CEL" | "RUT" => egui::Color32::from_rgb(198, 91, 50),
        "CUP" | "CUT" | "CUL" => muted(198, 91, 50),
        "NEP" | "NET" | "NEL" => egui::Color32::from_rgb(100, 155, 255),
        "NDP" | "NDT" | "NDL" | "NUP" | "NUT" | "NUL" => muted(59, 130, 246),
        "UEP" | "UET" | "UEL" | "UVR" => egui::Color32::from_rgb(168, 85, 247),
        "UDP" | "UDT" | "UDL" | "UUP" | "UUT" | "UUL" => muted(168, 85, 247),
        "POP" | "AOP" => egui::Color32::from_rgb(120, 120, 128),
        "DEV" => egui::Color32::from_rgb(255, 158, 170),
        "FRK" => egui::Color32::from_rgb(34, 211, 238),
        "CLO" => egui::Color32::from_rgb(199, 210, 254),
        "UNC" => egui::Color32::from_rgb(113, 113, 122),
        "BRK" => egui::Color32::from_rgb(82, 82, 91),
        "UBI" => egui::Color32::from_rgb(217, 249, 157),
        "USC" => egui::Color32::from_rgb(255, 239, 208),
        "OPT" => egui::Color32::from_rgb(253, 224, 71),
        _ => return None,
    })
}

fn append_info_text(job: &mut egui::text::LayoutJob, text: &str, mut format: egui::TextFormat) {
    let trimmed = text.trim();
    if trimmed.len() == 3
        && let Some(color) = installation_badge(trimmed).and_then(installation_palette_color)
    {
        format.color = color;
        job.append(text, 0.0, format);
        return;
    }

    let mut cursor = 0;
    for (start, _) in text.match_indices('[') {
        let Some(badge) = text
            .get(start..start + 5)
            .filter(|badge| badge.ends_with(']'))
        else {
            continue;
        };
        let Some(color) = installation_badge(badge).and_then(installation_palette_color) else {
            continue;
        };
        if cursor < start {
            job.append(&text[cursor..start], 0.0, format.clone());
        }
        let mut badge_format = format.clone();
        badge_format.color = color;
        job.append(badge, 0.0, badge_format);
        cursor = start + badge.len();
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, format);
    }
}

fn info_text_layout(
    text: &str,
    font_id: egui::FontId,
    color: egui::Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    append_info_text(&mut job, text, egui::TextFormat::simple(font_id, color));
    job
}

fn binary_current_color(current: Option<bool>) -> Option<egui::Color32> {
    match current {
        Some(true) => Some(egui::Color32::from_rgb(130, 225, 145)),
        Some(false) => Some(egui::Color32::from_rgb(255, 110, 110)),
        None => None,
    }
}

fn uncompiled_changes_color(value: &str) -> Option<egui::Color32> {
    let status = value
        .trim()
        .split(|character: char| !character.is_ascii_alphabetic())
        .next()?;
    if status.eq_ignore_ascii_case("Unknown") {
        Some(egui::Color32::from_rgb(255, 220, 100))
    } else if status.eq_ignore_ascii_case("No") {
        binary_current_color(Some(true))
    } else if status.eq_ignore_ascii_case("Yes") {
        binary_current_color(Some(false))
    } else {
        None
    }
}

fn append_uncompiled_changes(
    job: &mut egui::text::LayoutJob,
    value: &str,
    font: egui::FontId,
    base: egui::Color32,
) {
    if value.contains(" · ") {
        use program_metadata::build_status::{SummaryTone, uncompiled_changes_clause_tone};

        for (index, clause) in value.split(" · ").enumerate() {
            if index > 0 {
                job.append(" · ", 0.0, egui::TextFormat::simple(font.clone(), base));
            }
            let color = match uncompiled_changes_clause_tone(clause) {
                SummaryTone::Good => binary_current_color(Some(true)).unwrap(),
                SummaryTone::Bad => binary_current_color(Some(false)).unwrap(),
                SummaryTone::Warning => egui::Color32::from_rgb(255, 220, 100),
                SummaryTone::Neutral => uncompiled_changes_color(clause).unwrap_or(base),
            };
            append_info_text(job, clause, egui::TextFormat::simple(font.clone(), color));
        }
        return;
    }

    // Older receipts and non-structured failure explanations retain their status
    // colour. A caveat in a legacy sentence must not turn a clean observation red.
    let color = uncompiled_changes_color(value).unwrap_or(base);
    let caveat = [
        "added: unknown",
        "full build status unknown",
        "scan incomplete",
    ]
    .into_iter()
    .filter_map(|caveat| value.find(caveat))
    .min()
    .unwrap_or(value.len());
    append_info_text(
        job,
        &value[..caveat],
        egui::TextFormat::simple(font.clone(), color),
    );
    if caveat < value.len() {
        append_info_text(
            job,
            &value[caveat..],
            egui::TextFormat::simple(font, egui::Color32::from_rgb(255, 220, 100)),
        );
    }
}

fn info_process_header_layout(
    header: &str,
    current: Option<bool>,
    script: Option<&crate::models::InfoScriptHeader>,
    font: egui::FontId,
    base: egui::Color32,
) -> egui::text::LayoutJob {
    let name = header
        .rsplit_once(" (pid ")
        .map_or(header, |(name, _)| name);
    let parts = script.and_then(|script| {
        let interpreter_end = script.name_range.start.checked_sub(2)?;
        if script.name_range.end != name.len() || script.name_range.is_empty() {
            return None;
        }
        let interpreter = name.get(..interpreter_end)?;
        let separator = name.get(interpreter_end..script.name_range.start)?;
        let script_name = name.get(script.name_range.clone())?;
        (!interpreter.is_empty() && separator == ": ").then_some((
            interpreter,
            separator,
            script_name,
            script.is_current,
        ))
    });
    let mut job = if let Some((interpreter, separator, script_name, script_current)) = parts {
        let mut job = info_text_layout(
            interpreter,
            font.clone(),
            binary_current_color(current).unwrap_or(base),
        );
        append_info_text(
            &mut job,
            separator,
            egui::TextFormat::simple(font.clone(), base),
        );
        append_info_text(
            &mut job,
            script_name,
            egui::TextFormat::simple(
                font.clone(),
                binary_current_color(script_current).unwrap_or(base),
            ),
        );
        job
    } else {
        // Invalid spans stay neutral rather than granting the whole combined
        // interpreter/script label the interpreter's status.
        let colour = if script.is_some() { None } else { current };
        info_text_layout(
            name,
            font.clone(),
            binary_current_color(colour).unwrap_or(base),
        )
    };
    append_info_text(
        &mut job,
        &header[name.len()..],
        egui::TextFormat::simple(font, base),
    );
    job
}

fn info_field_label_color(scope: InfoFieldScope) -> egui::Color32 {
    match scope {
        InfoFieldScope::Neutral => egui::Color32::from_rgba_unmultiplied(255, 255, 255, 170),
        InfoFieldScope::Window => egui::Color32::from_rgb(144, 166, 188),
        InfoFieldScope::RunningInstance => egui::Color32::from_rgb(146, 180, 160),
        InfoFieldScope::InstanceContext => egui::Color32::from_rgb(188, 152, 165),
        InfoFieldScope::Installation => egui::Color32::from_rgb(184, 167, 143),
    }
}

fn info_popup_layout(
    heading: &str,
    subtitle: &str,
    rows: &[InfoPopupRow],
    body_font: egui::FontId,
    heading_font: egui::FontId,
) -> (egui::text::LayoutJob, Vec<usize>) {
    info_popup_layout_with_label_width(heading, subtitle, rows, body_font, heading_font, 0)
}

fn info_popup_layout_with_label_width(
    heading: &str,
    subtitle: &str,
    rows: &[InfoPopupRow],
    body_font: egui::FontId,
    heading_font: egui::FontId,
    minimum_label_width: usize,
) -> (egui::text::LayoutJob, Vec<usize>) {
    let mut layout_job = egui::text::LayoutJob::default();
    let mut divider_cursors = Vec::new();
    let format = |font_id: egui::FontId, color: egui::Color32| egui::TextFormat {
        font_id,
        color,
        ..Default::default()
    };
    let mut divider = |job: &mut egui::text::LayoutJob| {
        divider_cursors.push(job.text.chars().count());
        job.append("\n", 0.0, format(body_font.clone(), egui::Color32::WHITE));
    };

    if !heading.is_empty() {
        append_info_text(
            &mut layout_job,
            heading,
            format(heading_font, egui::Color32::WHITE),
        );
        layout_job.append("\n", 0.0, format(body_font.clone(), egui::Color32::WHITE));
    }
    if !subtitle.is_empty() {
        append_info_text(
            &mut layout_job,
            subtitle,
            format(
                body_font.clone(),
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 170),
            ),
        );
        layout_job.append("\n\n", 0.0, format(body_font.clone(), egui::Color32::WHITE));
    }

    let label_width = rows
        .iter()
        .map(|row| row.label.chars().count())
        .max()
        .unwrap_or(0)
        .max(minimum_label_width);
    for row in rows {
        if row.separator_before {
            divider(&mut layout_job);
        }
        let label = format!("{:<label_width$}  ", row.label);
        let label_color = info_field_label_color(row.scope);
        let value_color = binary_current_color(row.binary_is_current).unwrap_or_else(|| match row
            .label
            .as_str()
        {
            "Type" => installation_type_color(&row.value).unwrap_or(egui::Color32::WHITE),
            "Uncompiled changes" => {
                uncompiled_changes_color(&row.value).unwrap_or(egui::Color32::WHITE)
            }
            "Latest version on disk (ELF build ID)" => egui::Color32::from_rgb(255, 236, 170),
            _ => egui::Color32::WHITE,
        });
        append_info_text(
            &mut layout_job,
            &label,
            format(body_font.clone(), label_color),
        );
        if row.label == "Uncompiled changes" {
            append_uncompiled_changes(
                &mut layout_job,
                &format!("{}\n", row.value),
                body_font.clone(),
                egui::Color32::WHITE,
            );
        } else {
            append_info_text(
                &mut layout_job,
                &format!("{}\n", row.value),
                format(body_font.clone(), value_color),
            );
        }
    }

    (layout_job, divider_cursors)
}

struct InfoText {
    job: egui::text::LayoutJob,
    raw: Option<String>,
    // Display-character boundaries mapped to raw UTF-8, including trailing strike marks.
    raw_boundaries: Vec<usize>,
}

impl InfoText {
    fn new(job: egui::text::LayoutJob) -> Self {
        if !job.text.contains(['\u{0335}', '\u{0336}']) {
            return Self {
                job,
                raw: None,
                raw_boundaries: Vec::new(),
            };
        }
        let raw = job.text.clone();
        let mut raw_boundaries = vec![0];
        for (start, character) in raw.char_indices() {
            let end = start + character.len_utf8();
            if crate::search::is_title_strikethrough_mark(character) {
                if raw_boundaries.len() > 1 {
                    *raw_boundaries.last_mut().unwrap() = end;
                }
            } else {
                raw_boundaries.push(end);
            }
        }
        Self {
            job: crate::search::render_title_strikethrough(job),
            raw: Some(raw),
            raw_boundaries,
        }
    }

    fn display_cursor(&self, raw_cursor: usize) -> usize {
        self.raw.as_deref().map_or(raw_cursor, |raw| {
            raw.chars()
                .take(raw_cursor)
                .filter(|character| !crate::search::is_title_strikethrough_mark(*character))
                .count()
        })
    }

    fn copy_checkpoint(
        &self,
        ctx: &egui::Context,
        id: egui::Id,
    ) -> Option<(usize, Option<egui::text::CCursorRange>)> {
        self.raw.as_ref()?;
        Some((
            ctx.output(|output| output.commands.len()),
            egui::text_edit::TextEditState::load(ctx, id)
                .and_then(|state| state.cursor.char_range()),
        ))
    }

    fn restore_raw_copy(
        &self,
        ctx: &egui::Context,
        editor: &egui::text_edit::TextEditOutput,
        checkpoint: Option<(usize, Option<egui::text::CCursorRange>)>,
    ) {
        let Some((command_start, before_selection)) = checkpoint else {
            return;
        };
        // Only replace this editor's clipboard commands. Cut may have collapsed its selection.
        let selections = [editor.cursor_range, before_selection];
        ctx.output_mut(|output| {
            for command in output.commands.iter_mut().skip(command_start) {
                let egui::OutputCommand::CopyText(copied) = command else {
                    continue;
                };
                for selection in selections.into_iter().flatten() {
                    let range = selection.as_sorted_char_range();
                    if range.is_empty() || range.end >= self.raw_boundaries.len() {
                        continue;
                    }
                    if selection.slice_str(&self.job.text) == copied {
                        let raw = self.raw.as_ref().unwrap();
                        *copied = raw
                            [self.raw_boundaries[range.start]..self.raw_boundaries[range.end]]
                            .to_owned();
                        break;
                    }
                }
            }
        });
    }
}

fn render_info_document(
    ui: &mut egui::Ui,
    heading: &str,
    subtitle: &str,
    rows: &[InfoPopupRow],
) -> egui::text_edit::TextEditOutput {
    let (layout_job, divider_cursors) = info_popup_layout(
        heading,
        subtitle,
        rows,
        egui::TextStyle::Monospace.resolve(ui.style()),
        egui::TextStyle::Heading.resolve(ui.style()),
    );
    let text = InfoText::new(layout_job);
    render_info_text(ui, &text, &divider_cursors)
}

fn render_info_text(
    ui: &mut egui::Ui,
    text: &InfoText,
    divider_cursors: &[usize],
) -> egui::text_edit::TextEditOutput {
    let divider_cursors: Vec<_> = divider_cursors
        .iter()
        .map(|cursor| text.display_cursor(*cursor))
        .collect();
    let document = &text.job.text;
    let mut immutable_document = document.as_str();
    let mut layouter = |ui: &egui::Ui, _text: &dyn egui::TextBuffer, _wrap_width: f32| {
        let mut job = text.job.clone();
        job.wrap.max_width = f32::INFINITY;
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };
    let id = ui.make_persistent_id(("info-popup-document", ui.ctx().viewport_id()));
    let previous_id = id.with("previous-info-text");
    let previous = ui
        .ctx()
        .data_mut(|data| data.get_temp::<Arc<str>>(previous_id));
    if previous.as_deref() != Some(document.as_str()) {
        if let Some(previous) = previous
            && let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), id)
            && let Some(range) = state.cursor.char_range()
        {
            state
                .cursor
                .set_char_range(Some(rebase_info_selection(&previous, document, range)));
            state.store(ui.ctx(), id);
        }
        ui.ctx()
            .data_mut(|data| data.insert_temp(previous_id, Arc::<str>::from(document.as_str())));
    }
    let checkpoint = text.copy_checkpoint(ui.ctx(), id);
    let before = egui::text_edit::TextEditState::load(ui.ctx(), id)
        .and_then(|state| state.cursor.char_range());
    let mut output = egui::TextEdit::multiline(&mut immutable_document)
        .id(id)
        .frame(false)
        .margin(egui::Margin::ZERO)
        .desired_width(f32::INFINITY)
        .desired_rows(1)
        .layouter(&mut layouter)
        .show(ui);
    InfoText::preserve_secondary_selection(ui, &mut output, before);
    text.restore_raw_copy(ui.ctx(), &output, checkpoint);
    text.show_copy_menu(ui, &output);
    // Paint inside the single selectable document instead of creating separate widgets.
    let clip = output.text_clip_rect.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clip);
    for cursor in divider_cursors {
        let row = output
            .galley
            .pos_from_cursor(egui::text::CCursor::new(cursor));
        let y = output.galley_pos.y + row.center().y;
        painter.line_segment(
            [egui::pos2(clip.left(), y), egui::pos2(clip.right(), y)],
            ui.visuals().widgets.noninteractive.bg_stroke,
        );
    }
    output
}

fn rebase_info_selection(
    old: &str,
    new: &str,
    mut range: egui::text::CCursorRange,
) -> egui::text::CCursorRange {
    let selected = range.slice_str(old);
    if !selected.is_empty()
        && let Some(start) = new.find(selected)
        && new.rfind(selected) == Some(start)
    {
        let start = new[..start].chars().count();
        let end = start + selected.chars().count();
        let forward = range.primary.index >= range.secondary.index;
        range.primary.index = if forward { end } else { start };
        range.secondary.index = if forward { start } else { end };
        return range;
    }
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let old_len = old.chars().count();
    let new_len = new.chars().count();
    let suffix = old
        .chars()
        .rev()
        .zip(new.chars().rev())
        .take(old_len.min(new_len) - prefix)
        .take_while(|(a, b)| a == b)
        .count();
    let map = |index: usize| {
        if index <= prefix {
            index
        } else if index >= old_len - suffix {
            (new_len - suffix + index.saturating_sub(old_len - suffix)).min(new_len)
        } else {
            index.min(new_len - suffix)
        }
    };
    range.primary.index = map(range.primary.index);
    range.secondary.index = map(range.secondary.index);
    range
}

#[cfg(test)]
fn copy_shown_info(data: &InfoPopupData) -> String {
    fn append_metadata(
        output: &mut String,
        sections: &[crate::models::InfoMetadataSection],
        indent: usize,
    ) {
        for section in sections {
            if section.rows.is_empty() && section.children.is_empty() {
                continue;
            }
            output.push_str(&format!("{:indent$}{}\n", "", section.header));
            let width = section
                .rows
                .iter()
                .map(|row| row.label.chars().count())
                .max()
                .unwrap_or(0);
            for row in &section.rows {
                output.push_str(&format!(
                    "{:padding$}{:<width$}  {}\n",
                    "",
                    row.label,
                    row.value,
                    padding = indent + 4
                ));
            }
            append_metadata(output, &section.children, indent + 4);
        }
    }
    let mut output = format!("{}\n{}\n\n", data.heading, data.subtitle);
    let mut append_rows = |rows: &[InfoPopupRow]| {
        let width = rows
            .iter()
            .map(|row| row.label.chars().count())
            .max()
            .unwrap_or(0);
        for row in rows {
            output.push_str(&format!("{:<width$}  {}\n", row.label, row.value));
        }
    };
    append_rows(&data.rows);
    if let Some(tree) = &data.process_tree {
        for section in &tree.sections {
            let indent = section.depth * 2;
            output.push_str(&format!("{:indent$}{}\n", "", section.header));
            let width = section
                .rows
                .iter()
                .map(|row| row.label.chars().count())
                .max()
                .unwrap_or(0);
            for row in &section.rows {
                output.push_str(&format!(
                    "{:padding$}{:<width$}  {}\n",
                    "",
                    row.label,
                    row.value,
                    padding = indent + 4
                ));
            }
            append_metadata(&mut output, &section.metadata_sections, indent + 4);
        }
        output.push_str(&format!("\n{}\n", tree.notice));
    }
    output
}

type InfoPopupOutput = (
    Vec<egui::text_edit::TextEditOutput>,
    Option<InfoUpdateTarget>,
);

pub(crate) fn render_info_popup_panel(ui: &mut egui::Ui, data: &InfoPopupData) -> InfoPopupOutput {
    if data.process_tree.is_none() {
        return (
            vec![render_info_document(
                ui,
                &data.heading,
                &data.subtitle,
                &data.rows,
            )],
            None,
        );
    }
    let (editor, update) = tree::render(ui, data);
    (vec![editor], update)
}

pub(crate) fn render_info_popup_scroll_area(
    ui: &mut egui::Ui,
    data: &InfoPopupData,
) -> egui::scroll_area::ScrollAreaOutput<InfoPopupOutput> {
    egui::ScrollArea::both()
        .id_salt(("show-info-scroll", ui.ctx().viewport_id()))
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: false,
            ..egui::scroll_area::ScrollSource::ALL
        })
        .auto_shrink([false, false])
        .wheel_scroll_multiplier(egui::Vec2::splat(data.scroll_sensitivity))
        .show(ui, |ui| render_info_popup_panel(ui, data))
}

pub(crate) fn bind_terminal_update_status(
    ctx: &egui::Context,
    info: egui::ViewportId,
    window: String,
    shared: Arc<std::sync::Mutex<crate::models::TerminalMaintenanceState>>,
    error: Option<String>,
) {
    updates::bind_terminal_status(ctx, info, window, shared, error);
}

pub(crate) fn show_terminal_update_status(ui: &mut egui::Ui) {
    updates::show_terminal_status(ui, ui.ctx().viewport_id());
}

pub(crate) fn window_update_dialog_is_open(ctx: &egui::Context) -> bool {
    updates::terminal_choice_is_open(ctx, egui::ViewportId::ROOT)
}

pub(crate) fn show_window_update_dialog(
    ctx: &egui::Context,
    clicked_target: Option<InfoUpdateTarget>,
) -> Option<PopupEvent> {
    updates::show(ctx, egui::ViewportId::ROOT, clicked_target)
}

pub(crate) fn render_info_popup_contents(
    ui: &mut egui::Ui,
    data: &InfoPopupData,
    popup_id: egui::ViewportId,
    event_sender: &Sender<PopupEvent>,
) {
    updates::show_terminal_status(ui, popup_id);
    let (_, update) = ui
        .with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            render_image_loader_filter(ui, data, popup_id);
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                render_info_popup_scroll_area(ui, data).inner
            })
            .inner
        })
        .inner;
    if let Some(event) = updates::show(ui.ctx(), popup_id, update) {
        let _ = event_sender.send(event);
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    if popup_id != egui::ViewportId::ROOT {
        crate::app::terminal_maintenance::show_inline_review(ui.ctx(), popup_id);
    }
}

fn image_loader_filter_id(viewport: egui::ViewportId) -> egui::Id {
    viewport.0.with("show-image-loader-helpers")
}

pub(crate) fn show_image_loader_helpers(ctx: &egui::Context, viewport: egui::ViewportId) -> bool {
    ctx.data(|data| {
        data.get_temp::<bool>(image_loader_filter_id(viewport))
            .unwrap_or(false)
    })
}

fn render_image_loader_filter(
    ui: &mut egui::Ui,
    data: &InfoPopupData,
    viewport: egui::ViewportId,
) -> Option<egui::Response> {
    let count = data.process_tree.as_ref()?.image_loader_helper_count;
    if count == 0 {
        return None;
    }
    let mut show = show_image_loader_helpers(ui.ctx(), viewport);
    let response = ui.checkbox(&mut show, format!("Show image-loader helpers ({count})"))
        .on_hover_text("Show captured image decoders and their dedicated sandbox wrappers. These processes are only hidden from this view, not stopped.");
    if response.changed() {
        ui.ctx()
            .data_mut(|data| data.insert_temp(image_loader_filter_id(viewport), show));
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
        ui.ctx().request_repaint_of(viewport);
    }
    Some(response)
}

pub(crate) fn info_popup_initial_size(
    ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    data: &InfoPopupData,
    default_size: [f32; 2],
    min_size: [f32; 2],
) -> [f32; 2] {
    fn isolate_metadata(
        ctx: &egui::Context,
        measurement: egui::Id,
        sections: &mut [crate::models::InfoMetadataSection],
    ) {
        for section in sections {
            section.default_open =
                process_info_section_is_open(ctx, section.id, section.default_open);
            section.id = measurement.with(section.id);
            isolate_metadata(ctx, measurement, &mut section.children);
        }
    }
    let screen_reserve = egui::vec2(32.0, 96.0);
    let monitor = ctx
        .input(|input| input.viewport().monitor_size)
        .unwrap_or(egui::Vec2::from(default_size) + screen_reserve);
    let maximum = (monitor - screen_reserve).max(egui::Vec2::splat(1.0));
    let width = default_size[0].min(maximum.x);
    let padding = 2.0 * f32::from(INFO_POPUP_MARGIN);
    let measurement_id = viewport_id
        .0
        .with(("initial-size", ctx.cumulative_pass_nr()));
    let mut measured = data.clone();
    // Isolate hidden widgets from the real popup's selection, focus and collapse state.
    if let Some(tree) = &mut measured.process_tree {
        for section in &mut tree.sections {
            section.default_open =
                process_info_section_is_open(ctx, section.id, section.default_open);
            section.id = measurement_id.with(section.id);
            isolate_metadata(ctx, measurement_id, &mut section.metadata_sections);
        }
    }
    let mut ui = egui::Ui::new(
        ctx.clone(),
        measurement_id,
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2((width - padding).max(1.0), (maximum.y - padding).max(1.0)),
            ))
            // A sizing_pass changes header alignment; use the real layout without painting it.
            .invisible(),
    );
    let filter_height =
        render_image_loader_filter(&mut ui, &measured, egui::ViewportId(measurement_id))
            .map_or(0.0, |response| {
                response.rect.height() + ui.spacing().item_spacing.y
            });
    let content = render_info_popup_scroll_area(&mut ui, &measured).content_size;
    let horizontal_scrollbar = if content.x > width - padding {
        ui.spacing().scroll.allocated_width()
    } else {
        0.0
    };
    let fitted_height = (content.y + filter_height + padding + horizontal_scrollbar)
        .ceil()
        .max(min_size[1]);
    let height = (fitted_height + 8.0).min(maximum.y);
    [width, height]
}

pub(crate) fn show_deferred_info_popup(
    ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    data: InfoPopupData,
    inner_size: [f32; 2],
    min_inner_size: [f32; 2],
    focus_requested: Arc<AtomicBool>,
    event_sender: Sender<PopupEvent>,
) {
    let builder = crate::icon::viewport(viewport_id)
        .with_title(data.title.clone())
        .with_inner_size(inner_size)
        .with_min_inner_size(min_inner_size)
        .with_resizable(true)
        .with_always_on_top();

    ctx.show_viewport_deferred(viewport_id, builder, move |ctx, _class| {
        let modal_open = ctx.memory(|memory| memory.top_modal_layer().is_some());
        let close_requested = ctx.input(|input| {
            input.viewport().close_requested()
                || (!modal_open
                    && (input.key_pressed(egui::Key::Escape) || input.key_pressed(egui::Key::F10)))
        });
        if close_requested {
            let _ = event_sender.send(PopupEvent::CloseInfo(viewport_id));
            ctx.request_repaint_of(egui::ViewportId::ROOT);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if focus_requested.swap(false, Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(20, 20, 20, 248))
                    .inner_margin(egui::Margin::same(INFO_POPUP_MARGIN)),
            )
            .show(ctx, |ui| {
                render_info_popup_contents(ui, &data, viewport_id, &event_sender);
            });
    });
}

#[cfg(test)]
mod tests;
