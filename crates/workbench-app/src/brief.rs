//! The brief panel: why the thread's work exists, from the product pipeline. It reads the `brief` artifact the daemon
//! kept when the thread started, the same JSON the pipeline's `get_work_brief` returns, and draws it with the skin's
//! colours like every other panel.

use crate::look::Look;
use crate::view::{amber, chip, section_label};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::Value;

/// How many customer quotes the panel shows; the rest are a link away on the Opportunity.
const QUOTES: usize = 3;
/// How much of a Proposal's pitch it shows.
const PITCH: usize = 480;

pub fn panel(brief: &Value, width: f32, theme: &Theme, look: &Look) -> Div {
    let mut sections: Vec<AnyElement> = Vec::new();
    sections.push(header(brief, theme).into_any_element());

    let opportunity = &brief["opportunity"];
    if let Some(name) = opportunity["name"].as_str() {
        let mut body = v_flex()
            .gap_1()
            .child(link_line(name, opportunity["url"].as_str(), theme));
        if let Some(summary) = text(&opportunity["summary"]) {
            body = body.child(muted(summary, theme));
        }
        if let (Some(customers), Some(evidence)) = (
            opportunity["customers"].as_i64(),
            opportunity["evidence"].as_i64(),
        ) {
            body = body.child(
                h_flex()
                    .gap_1p5()
                    .child(chip(format!("{customers} customers"), theme))
                    .child(chip(format!("{evidence} Signals"), theme)),
            );
        }
        sections.push(section("Problem", body, theme).into_any_element());
    }

    let mut quotes: Vec<&Value> = Vec::new();
    if brief["signal"].is_object() {
        quotes.push(&brief["signal"]);
    }
    quotes.extend(list(brief, "signals").iter().take(QUOTES));
    if !quotes.is_empty() {
        let body = v_flex()
            .gap_2()
            .children(quotes.into_iter().map(|s| quote(s, theme)));
        sections.push(section("What customers said", body, theme).into_any_element());
    }

    for proposal in list(brief, "proposals") {
        let name = proposal["name"].as_str().unwrap_or("Proposal");
        let mut body = v_flex().gap_1().child(
            h_flex()
                .gap_2()
                .child(link_line(name, proposal["url"].as_str(), theme))
                .children(text(&proposal["status"]).map(|s| chip(s.to_string(), theme))),
        );
        if let Some(pitch) = text(&proposal["body"]) {
            body = body.child(muted(&shorten(pitch, PITCH), theme));
        }
        sections.push(section("Pitch", body, theme).into_any_element());
    }

    let designs = list(brief, "designs");
    if !designs.is_empty() {
        let body = v_flex().gap_1().children(designs.iter().map(|d| {
            link_line(
                d["title"].as_str().unwrap_or("Design"),
                d["url"].as_str(),
                theme,
            )
        }));
        sections.push(section("Designs", body, theme).into_any_element());
    }

    let questions = list(brief, "open_questions");
    if !questions.is_empty() {
        let body = v_flex().gap_2().children(questions.iter().map(|q| {
            let blocking = q["blocking"].as_bool() == Some(true);
            v_flex()
                .gap_0p5()
                .child(q["question"].as_str().unwrap_or("").to_string())
                .when(blocking, |el| {
                    el.child(div().text_xs().text_color(amber(theme)).child("Blocking"))
                })
                .children(text(&q["context"]).map(|c| muted(c, theme)))
        }));
        sections.push(section("Open questions", body, theme).into_any_element());
    }

    let decisions = list(brief, "decisions");
    if !decisions.is_empty() {
        let body = v_flex().gap_1().children(decisions.iter().map(|d| {
            link_line(
                d["decision"].as_str().unwrap_or(""),
                d["url"].as_str(),
                theme,
            )
        }));
        sections.push(section("Decided", body, theme).into_any_element());
    }

    let prs = list(brief, "pull_requests");
    if !prs.is_empty() {
        let body = v_flex().gap_1().children(prs.iter().map(|pr| {
            let name = format!(
                "{}#{}{}",
                pr["repo"].as_str().unwrap_or(""),
                pr["number"].as_i64().unwrap_or(0),
                if pr["draft"].as_bool() == Some(true) {
                    " (draft)"
                } else {
                    ""
                }
            );
            link_line(&name, pr["url"].as_str(), theme)
        }));
        sections.push(section("Pull requests", body, theme).into_any_element());
    }

    if let Some(note) = text(&brief["note"]) {
        sections.push(muted(note, theme).into_any_element());
    }

    v_flex()
        .w(px(width))
        .flex_none()
        .h_full()
        .bg(theme.sidebar)
        .border_l_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .gap_2()
                .px(look.space(12.))
                .py(look.space(8.))
                .border_b_1()
                .border_color(theme.border)
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Brief"))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("from the product pipeline"),
                ),
        )
        .child(
            v_flex()
                .id("brief")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(look.space(12.))
                .py(look.space(10.))
                .gap(look.space(14.))
                .text_sm()
                .children(sections),
        )
}

/// What the work is: the issue with its state, or the kind of item, and who else picked it up.
fn header(brief: &Value, theme: &Theme) -> Div {
    let issue = &brief["issue"];
    let title = match (issue["identifier"].as_str(), issue["title"].as_str()) {
        (Some(id), Some(title)) => format!("{id} · {title}"),
        (Some(id), None) => id.to_string(),
        _ => brief["item"]["kind"].as_str().unwrap_or("Work").to_string(),
    };
    let mut chips = h_flex().gap_1p5().flex_wrap();
    for key in ["state", "priority", "cycle"] {
        if let Some(value) = text(&issue[key]) {
            chips = chips.child(chip(value.to_string(), theme));
        }
    }
    if let Some(who) = brief["picked_up_by"]["email"].as_str() {
        chips = chips.child(
            div()
                .text_xs()
                .text_color(amber(theme))
                .child(format!("picked up by {who}")),
        );
    }
    v_flex()
        .gap_1p5()
        .child(link_line(&title, issue["url"].as_str(), theme).font_weight(FontWeight::SEMIBOLD))
        .child(chips)
}

fn section(label: &str, body: impl IntoElement, theme: &Theme) -> Div {
    v_flex()
        .gap_1()
        .child(section_label(label.to_string(), theme).px_0())
        .child(body)
}

fn quote(signal: &Value, theme: &Theme) -> Div {
    let said = text(&signal["quote"])
        .or_else(|| text(&signal["summary"]))
        .unwrap_or("");
    let who = text(&signal["speaker_role"]).unwrap_or("customer");
    let source = text(&signal["source"]).unwrap_or("");
    let company = text(&signal["company"])
        .map(|c| format!(" at {c}"))
        .unwrap_or_default();
    v_flex()
        .gap_0p5()
        .pl_2()
        .border_l_2()
        .border_color(theme.border)
        .child(format!("“{}”", said.trim()))
        .child(muted(&format!("{who}{company} · {source}"), theme).text_xs())
}

/// A line of text that opens its link in the browser when it has one.
fn link_line(label: &str, url: Option<&str>, theme: &Theme) -> Stateful<Div> {
    let line = div().id(SharedString::from(format!(
        "link-{label}-{}",
        url.unwrap_or("")
    )));
    match url.filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
        Some(url) => {
            let url = url.to_string();
            line.cursor_pointer()
                .text_color(theme.link)
                .hover(|el| el.underline())
                .on_click(move |_, _, cx| cx.open_url(&url))
                .child(label.to_string())
        }
        None => line.child(label.to_string()),
    }
}

fn muted(text: &str, theme: &Theme) -> Div {
    div()
        .text_color(theme.muted_foreground)
        .child(text.to_string())
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn list<'a>(brief: &'a Value, key: &str) -> &'a [Value] {
    brief[key].as_array().map_or(&[], Vec::as_slice)
}

fn shorten(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    format!(
        "{}…",
        text.chars().take(most - 1).collect::<String>().trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::shorten;

    #[test]
    fn long_pitches_are_cut_at_a_character_not_a_byte() {
        assert_eq!(shorten("abc", 5), "abc");
        assert_eq!(shorten("ação ação", 5), "ação…");
    }
}
