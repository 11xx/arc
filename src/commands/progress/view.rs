//! The view of a progress report for a person at a terminal: a title, a bar
//! and one line per item. It shortens what it shows: a topic for a filename,
//! an age for a time. `--plain` and `--json` carry every recorded fact.

use super::{
    Counts, ItemRow, ProgressReport, ProjectProgress, RelatedReport, SeriesReport, WaitingQuestion,
};
use crate::terminal::{fill, Look, BOLD, CYAN, DIM, GREEN, RED, YELLOW};
use chrono::{DateTime, Utc};

/// The bar's cells.
const BAR: usize = 20;
/// The widest the title column grows. A longer title continues on the next
/// line, under itself.
const TITLE_COLUMN: usize = 56;
/// The columns a narrow terminal keeps free after a stage, enough for a
/// revision and an age.
const DETAIL: usize = 20;
/// Maximum open person questions shown inline in a default terminal listing
/// before pointing to `arc journal questions` or `--all`.
const WAITING_QUESTIONS_DEFAULT_LIMIT: usize = 5;
/// Maximum settled rows shown inline for a single active series in bare
/// `arc progress` before folding them into a compact summary line. When
/// multiple active series are listed, settled rows always fold.
const SETTLED_INLINE_LIMIT: usize = 3;

pub(super) struct View {
    look: Look,
    now: DateTime<Utc>,
    lines: Vec<String>,
}

impl View {
    pub(super) fn new(look: Look, now: DateTime<Utc>) -> Self {
        Self {
            look,
            now,
            lines: Vec::new(),
        }
    }

    pub(super) fn finish(self) -> String {
        self.lines.join("\n")
    }

    /// One project's report: its series, the related series of other
    /// projects, then the questions that wait on a person. When `compact` is
    /// set, active series with remaining work appear first (folding settled
    /// items when multiple active series are shown or many items are settled),
    /// unretired series with `0 open` and `0 in flight` collapse into a
    /// separate `ready to retire` section with retire hints, and verbose
    /// waiting-question lists cap to a compact preview.
    pub(super) fn project(&mut self, report: &ProgressReport, compact: bool) {
        if report.series.is_empty() {
            self.lines.push(
                "no active progress series; start one with `arc progress start <topic> --title <title>`"
                    .to_string(),
            );
        }
        if compact {
            let (retire_candidates, active): (Vec<&SeriesReport>, Vec<&SeriesReport>) = report
                .series
                .iter()
                .partition(|series| is_retire_candidate(series));
            let multiple_active = active.len() > 1;
            for series in &active {
                self.blank();
                let settled_count = series
                    .items
                    .iter()
                    .filter(|row| is_settled_row(row))
                    .count();
                let fold_settled =
                    settled_count > 0 && (multiple_active || settled_count > SETTLED_INLINE_LIMIT);
                self.series_with_mode(series, fold_settled);
            }
            if !retire_candidates.is_empty() {
                self.section(&format!("ready to retire ({})", retire_candidates.len()));
                self.blank();
                for series in &retire_candidates {
                    self.series_collapsed(series);
                }
            }
        } else {
            for series in &report.series {
                self.blank();
                self.series(series);
            }
        }
        if !report.related.is_empty() {
            self.section("related series in other projects");
            for related in &report.related {
                self.blank();
                self.related(related);
            }
        }
        if !report.waiting_on_person.is_empty() {
            self.section(&format!(
                "waiting on a person ({})",
                report.waiting_on_person.len()
            ));
            self.blank();
            let shown = if compact {
                report
                    .waiting_on_person
                    .len()
                    .min(WAITING_QUESTIONS_DEFAULT_LIMIT)
            } else {
                report.waiting_on_person.len()
            };
            for question in &report.waiting_on_person[..shown] {
                self.question(question);
            }
            let omitted = report.waiting_on_person.len().saturating_sub(shown);
            if omitted > 0 {
                self.lines.push(format!(
                    "  {}",
                    self.dim(&format!(
                        "+{omitted} more — arc journal questions (or pass --all)"
                    ))
                ));
            }
        }
    }

    /// Every project's series, each project under its own heading.
    pub(super) fn workspace(&mut self, projects: &[ProjectProgress]) {
        if projects.is_empty() {
            self.lines.push("no active progress series".to_string());
        }
        for project in projects {
            self.blank();
            let count = match project.series.len() {
                1 => "(1 series)".to_string(),
                count => format!("({count} series)"),
            };
            self.lines.push(format!(
                "{} {} {}",
                self.dim("──"),
                self.look.paint(&format!("{BOLD};{CYAN}"), &project.project),
                self.dim(&count)
            ));
            for series in &project.series {
                self.blank();
                self.series(series);
            }
        }
    }

    fn dim(&self, text: &str) -> String {
        self.look.paint(DIM, text)
    }

    /// A blank line, unless the view is empty or already ends with one.
    fn blank(&mut self) {
        if self.lines.last().is_some_and(|line| !line.is_empty()) {
            self.lines.push(String::new());
        }
    }

    /// The faint line of small facts under a bar.
    fn facts(&mut self, facts: &[String]) {
        for text in self.look.wrap(&facts.join(" · "), 0) {
            self.lines.push(self.dim(&text));
        }
    }

    fn section(&mut self, name: &str) {
        self.blank();
        self.lines.push(format!(
            "{} {}",
            self.dim("──"),
            self.look.paint(BOLD, name)
        ));
    }

    fn series_collapsed(&mut self, series: &SeriesReport) {
        let name = topic(&series.file);
        if series.counts.items > 0 && series.counts.complete == series.counts.items {
            self.lines.push(format!(
                "{} {}  {}  {}",
                self.look.paint(GREEN, "✓"),
                self.look.paint(BOLD, &series.title),
                self.look.paint(
                    GREEN,
                    &format!(
                        "{} of {} · 100%",
                        series.counts.complete, series.counts.items
                    )
                ),
                self.dim(&format!(
                    "complete — arc progress retire {name} (or pass --all)"
                ))
            ));
        } else if series.counts.items == 0 {
            self.lines.push(format!(
                "{} {}  {}  {}",
                self.dim("·"),
                self.look.paint(BOLD, &series.title),
                self.dim("no items"),
                self.dim(&format!(
                    "0 open — arc progress retire {name} (or pass --all)"
                ))
            ));
        } else {
            let pct = series.counts.percent.unwrap_or(0);
            let mut summary = format!(
                "{} of {} · {pct}%",
                series.counts.complete, series.counts.items
            );
            if series.counts.closed > 0 {
                summary.push_str(&format!(" · {} closed", series.counts.closed));
            }
            self.lines.push(format!(
                "{} {}  {}  {}",
                self.dim("·"),
                self.look.paint(BOLD, &series.title),
                self.dim(&summary),
                self.dim(&format!(
                    "0 open — arc progress retire {name} (or pass --all)"
                ))
            ));
        }
    }

    fn series(&mut self, series: &SeriesReport) {
        self.series_with_mode(series, false);
    }

    fn series_with_mode(&mut self, series: &SeriesReport, fold_settled: bool) {
        let series_proof_required = series.proof == Some(crate::journal::ProofMode::Required);
        if series_proof_required {
            self.lines.push(format!(
                "{} {}",
                self.look.paint(BOLD, &series.title),
                self.dim("[proof: required]")
            ));
        } else {
            self.lines.push(self.look.paint(BOLD, &series.title));
        }
        self.lines.push(self.bar(&series.counts, None));
        if !series.related.is_empty() {
            let named: Vec<String> = series
                .related
                .iter()
                .map(|relation| {
                    let (arrow, state) = match relation.mutual {
                        Some(true) => ("↔", ""),
                        Some(false) => ("→", " (one-sided)"),
                        None => ("→", " (unread)"),
                    };
                    format!(
                        "{arrow} {}::{}{}",
                        self.look.paint(CYAN, &relation.project),
                        topic(&relation.file),
                        self.dim(state)
                    )
                })
                .collect();
            self.lines.push(named.join("  "));
        }
        let mut facts = vec![topic(&series.file)];
        if let Some(retired) = &series.retired {
            facts.push(match &retired.by {
                Some(by) => format!("retired {} by {by}", self.age(&retired.at)),
                None => format!("retired {}", self.age(&retired.at)),
            });
        }
        if let Some(plan) = &series.follows {
            facts.push(format!("follows {plan}"));
        }
        let start = series.counts.since_start;
        let edits: Vec<String> = [
            (start.added, "added"),
            (start.dropped, "dropped"),
            (start.split, "split"),
            (start.transferred, "transferred"),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, edit)| format!("{count} {edit}"))
        .collect();
        if !edits.is_empty() {
            facts.push(format!("{} since the start", edits.join(", ")));
        }
        self.facts(&facts);
        if !series.items.is_empty() {
            self.blank();
            if fold_settled {
                let (settled, visible): (Vec<&ItemRow>, Vec<&ItemRow>) =
                    series.items.iter().partition(|row| is_settled_row(row));
                if !visible.is_empty() {
                    self.rows_refs(&visible, series_proof_required);
                }
                if !settled.is_empty() {
                    let breakdown = settled_breakdown(&settled);
                    let noun = if settled.len() == 1 { "item" } else { "items" };
                    self.lines.push(format!(
                        "  {}",
                        self.dim(&format!(
                            "... {} settled {noun} hidden ({breakdown}) — pass {} or --all to show",
                            settled.len(),
                            topic(&series.file)
                        ))
                    ));
                }
            } else {
                self.rows(&series.items, series_proof_required);
            }
        }
    }

    /// Another project's series in compact form: its bar and what is in
    /// flight there.
    fn related(&mut self, related: &RelatedReport) {
        let project = self.look.paint(CYAN, &related.project);
        let Some(counts) = &related.counts else {
            self.lines.push(format!(
                "{project}::{}  {} {}",
                topic(&related.file),
                self.look.paint(RED, "unavailable"),
                self.dim(&format!(
                    "({})",
                    related.unavailable.as_deref().unwrap_or("unread")
                ))
            ));
            return;
        };
        self.lines.push(format!(
            "{project} {} {}",
            self.dim("·"),
            self.look
                .paint(BOLD, related.title.as_deref().unwrap_or_default())
        ));
        let landed = related
            .last_integration
            .as_ref()
            .map(|landing| format!("last integrated {}", self.age(&landing.at)));
        self.lines.push(self.bar(counts, landed));
        let mut facts = vec![topic(&related.file)];
        if let Some(retired) = &related.retired {
            facts.push(format!("retired {}", self.age(&retired.at)));
        }
        let ours: Vec<String> = related
            .related_from
            .iter()
            .map(|file| topic(file))
            .collect();
        if !ours.is_empty() {
            facts.push(format!("related to {}", ours.join(", ")));
        }
        self.facts(&facts);
        self.rows(&related.in_flight, false);
    }

    /// The bar and the counts it draws, each count in its cells' colour.
    fn bar(&self, counts: &Counts, last: Option<String>) -> String {
        let rest = counts
            .items
            .saturating_sub(counts.complete + counts.in_flight);
        let [complete, in_flight, open] = cells([counts.complete, counts.in_flight, rest], BAR);
        let bar = format!(
            "{}{}{}",
            self.look.paint(GREEN, &"█".repeat(complete)),
            self.look.paint(YELLOW, &"▒".repeat(in_flight)),
            self.dim(&"░".repeat(open))
        );
        let share = match counts.percent {
            Some(percent) => format!(
                "{} {} {percent}%",
                self.look
                    .paint(GREEN, &format!("{} of {}", counts.complete, counts.items)),
                self.dim("·")
            ),
            None => self.dim("no items"),
        };
        let mut rest = Vec::new();
        if counts.in_flight > 0 {
            rest.push(
                self.look
                    .paint(YELLOW, &format!("{} in flight", counts.in_flight)),
            );
        }
        if counts.claimed > 0 {
            rest.push(
                self.look
                    .paint(CYAN, &format!("{} claimed", counts.claimed)),
            );
        }
        if counts.blocked > 0 {
            rest.push(self.dim(&format!("{} blocked", counts.blocked)));
        }
        if counts.waiting > 0 {
            rest.push(
                self.look
                    .paint(YELLOW, &format!("{} waiting", counts.waiting)),
            );
        }
        if counts.open > 0 {
            rest.push(format!("{} open", counts.open));
        }
        if counts.closed > 0 {
            rest.push(self.look.paint(
                RED,
                &format!("{} closed without integrating", counts.closed),
            ));
        }
        rest.extend(last.map(|last| self.dim(&last)));
        if rest.is_empty() {
            format!("{bar}  {share}")
        } else {
            format!("{bar}  {share}   {}", rest.join(&self.dim(" · ")))
        }
    }

    /// One line per item: a mark, its id and title, then the stage and what
    /// the ledger records beside it. An open item carries its mark alone,
    /// and an open item that waits on a question reads `waiting`. A title
    /// wider than its column continues under itself, and the question an
    /// item waits on and a note each take lines of their own there.
    fn rows(&mut self, rows: &[ItemRow], series_proof_required: bool) {
        let refs: Vec<&ItemRow> = rows.iter().collect();
        self.rows_refs(&refs, series_proof_required);
    }

    fn rows_refs(&mut self, rows: &[&ItemRow], series_proof_required: bool) {
        let ids = rows.iter().map(|row| row.id.len()).max().unwrap_or(0);
        let indent = ids + 6;
        let staged = || rows.iter().copied().filter(|row| shown(row) != "open");
        let stages = staged().map(|row| shown(row).len()).max().unwrap_or(0);
        let column = self.look.width.map_or(TITLE_COLUMN, |width| {
            width
                .saturating_sub(indent + stages + DETAIL + 4)
                .clamp(24, TITLE_COLUMN)
        });
        let titles = staged()
            .map(|row| row.title.chars().count())
            .max()
            .unwrap_or(0)
            .min(column);
        let proof_override = |row: &ItemRow| -> Option<&'static str> {
            if matches!(row.stage, "dropped" | "split" | "transferred") {
                return None;
            }
            if row.proof_required && !series_proof_required {
                Some("[proof: required]")
            } else if !row.proof_required && series_proof_required {
                Some("[proof: none]")
            } else {
                None
            }
        };
        for &row in rows {
            let stage = shown(row);
            let (mark, style) = mark(stage);
            let override_tag = proof_override(row);
            let title = if stage != "open" && row.title.chars().count() > titles {
                fill(&row.title, titles)
            } else {
                vec![row.title.clone()]
            };
            let faded = |text: &str| match row.stage {
                "dropped" | "split" | "transferred" => self.dim(text),
                _ => text.to_string(),
            };
            let mut line = format!(
                "  {} {}{}  {}",
                self.look.paint(style, mark),
                self.dim(&row.id),
                " ".repeat(ids - row.id.len()),
                faded(&title[0])
            );
            if stage != "open" {
                line.push_str(&" ".repeat(titles.saturating_sub(title[0].chars().count())));
                line.push_str("  ");
                line.push_str(&self.look.paint(style, stage));
                let detail = self.detail(row, override_tag);
                if !detail.is_empty() {
                    line.push_str(&" ".repeat(stages - stage.len()));
                    line.push_str("  ");
                    line.push_str(&detail);
                }
            } else if let Some(tag) = override_tag {
                line.push_str("  ");
                line.push_str(&self.dim(tag));
            }
            let mut lines = vec![line];
            for text in &title[1..] {
                lines.push(format!("{}{}", " ".repeat(indent), faded(text)));
            }
            let question = row.waiting.as_ref().map(|waiting| {
                waiting
                    .heading
                    .clone()
                    .unwrap_or_else(|| format!("question {} of {}", waiting.question, waiting.file))
            });
            let source_line = row.source.as_ref().and_then(|source| {
                let named = match &source.project {
                    Some(project) => format!("{project}::{}", source.file),
                    None => source.file.clone(),
                };
                if source.drift {
                    Some((true, format!("source still open: {named}")))
                } else if stage == "open" {
                    Some((false, format!("from {named}")))
                } else {
                    None
                }
            });
            for text in question
                .iter()
                .chain(&row.note)
                .flat_map(|text| self.look.wrap(text, indent))
            {
                lines.push(format!("{}{}", " ".repeat(indent), self.dim(&text)));
            }
            if let Some((is_drift, text)) = source_line {
                for wrapped in self.look.wrap(&text, indent) {
                    let styled = if is_drift {
                        self.look.paint(YELLOW, &wrapped)
                    } else {
                        self.dim(&wrapped)
                    };
                    lines.push(format!("{}{styled}", " ".repeat(indent)));
                }
            }
            self.lines.extend(lines);
        }
    }

    fn detail(&self, row: &ItemRow, proof_override: Option<&'static str>) -> String {
        let mut parts = Vec::new();
        if row.stage == "integrated" {
            if let Some(revision) = &row.revision {
                parts.push(self.dim(&revision.chars().take(8).collect::<String>()));
            }
            if let Some(at) = &row.integrated_at {
                parts.push(self.dim(&self.age(at)));
            }
            if row.proved && !row.proved_by.is_empty() {
                parts.push(
                    self.look
                        .paint(GREEN, &format!("proved by {}", row.proved_by.join(", "))),
                );
            }
        } else {
            parts.extend(row.verdict.map(str::to_string));
            if let Some(change) = &row.change {
                parts.push(self.dim(&match &row.project {
                    Some(project) => format!("{project}::{change}"),
                    None => change.clone(),
                }));
            }
            match row.changes_requested_rounds {
                0 => {}
                1 => parts.push(self.dim("1 round asked for changes")),
                rounds => parts.push(self.dim(&format!("{rounds} rounds asked for changes"))),
            }
            if let Some(holder) = &row.held_by {
                parts.push(self.dim(&format!("held by {holder}")));
            }
            if let Some(dispatch) = &row.dispatch {
                parts.push(self.dim(&format!(
                    "dispatched to {} {}{}",
                    dispatch.to,
                    self.age(&dispatch.at),
                    if dispatch.bound { "" } else { ", unbound" }
                )));
            }
            if let Some(t3) = &row.t3_delegates {
                let noun = if t3.unbound_count == 1 {
                    "delegate"
                } else {
                    "delegates"
                };
                let active = if t3.active_count > 0 {
                    format!(" ({} active)", t3.active_count)
                } else {
                    String::new()
                };
                let hint = t3
                    .bind_hint
                    .as_deref()
                    .map(|h| format!("; {h}"))
                    .unwrap_or_default();
                parts.push(self.dim(&format!(
                    "{} t3 {noun} unbound{active}{hint}",
                    t3.unbound_count
                )));
            }
            if let Some(by) = &row.resolved_by {
                parts.push(self.dim(&format!("by {}", by.target)));
            }
            if let Some(claim) = &row.claimed {
                let lane = claim
                    .lane
                    .as_deref()
                    .map(|topic| format!(" (lane {topic})"))
                    .unwrap_or_default();
                parts.push(self.dim(&format!(
                    "claimed by {} {}{lane}",
                    claim.owner,
                    self.age(&claim.at)
                )));
            }
            if !row.blocked_by.is_empty() {
                let blockers: Vec<String> = row
                    .blocked_by
                    .iter()
                    .map(super::reader::Blocker::display_short)
                    .collect();
                parts.push(self.dim(&format!("blocked by {}", blockers.join(", "))));
            }
        }
        if let Some(wave) = &row.wave {
            parts.push(self.dim(&format!("wave {wave}")));
        }
        if let Some(tag) = proof_override {
            parts.push(self.dim(tag));
        }
        if row.waiting.is_some() && row.stage != "open" {
            parts.push(self.look.paint(YELLOW, "waiting"));
        }
        if !row.split_into.is_empty() {
            parts.push(self.dim(&format!("into {}", row.split_into.join(", "))));
        }
        if let Some(dest) = &row.transferred_to {
            parts.push(self.dim(&format!("-> {}", short_item_ref(dest))));
        }
        if let Some(src) = &row.transferred_from {
            parts.push(self.dim(&format!("from {}", short_item_ref(src))));
        }
        parts.join(&self.dim(" · "))
    }

    fn question(&mut self, question: &WaitingQuestion) {
        let handle = format!(
            "{} {} · asked {}",
            question.file,
            question.question,
            self.age(&question.asked_at)
        );
        let mark = self.look.paint(YELLOW, "?");
        let Some(heading) = &question.heading else {
            self.lines.push(format!("  {mark} {}", self.dim(&handle)));
            return;
        };
        for (index, text) in self.look.wrap(heading, 4).into_iter().enumerate() {
            self.lines.push(match index {
                0 => format!("  {mark} {text}"),
                _ => format!("    {text}"),
            });
        }
        self.lines.push(format!("    {}", self.dim(&handle)));
    }

    /// How long ago a recorded time was, to one unit; the time as recorded
    /// when it does not parse or is yet to come.
    fn age(&self, at: &str) -> String {
        let Ok(then) = DateTime::parse_from_rfc3339(at) else {
            return at.to_string();
        };
        if then > self.now {
            return at.to_string();
        }
        match (self.now - then.with_timezone(&Utc)).num_seconds() {
            ..=59 => "just now".to_string(),
            seconds @ 60..=3_599 => format!("{}m ago", seconds / 60),
            seconds @ 3_600..=172_799 => format!("{}h ago", seconds / 3_600),
            seconds => format!("{}d ago", seconds / 86_400),
        }
    }
}

/// Whether an unretired series has no remaining open or in-flight work
/// (`0 open` and `0 in flight`), eligible for collapsing into the `ready to
/// retire` section of default terminal listings.
fn is_retire_candidate(series: &SeriesReport) -> bool {
    series.retired.is_none() && series.counts.open == 0 && series.counts.in_flight == 0
}

/// Whether an item row is already settled (complete or inactive) and can be
/// folded into a summary line in compact multi-series terminal listings.
fn is_settled_row(row: &ItemRow) -> bool {
    matches!(
        row.stage,
        "integrated" | "done" | "dropped" | "split" | "transferred"
    )
}

fn settled_breakdown(rows: &[&ItemRow]) -> String {
    let stages = ["integrated", "done", "dropped", "split", "transferred"];
    stages
        .iter()
        .filter_map(|&stage| {
            let count = rows.iter().filter(|row| row.stage == stage).count();
            (count > 0).then(|| format!("{count} {stage}"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The topic a series is named by on the command line, or its filename when
/// that is not an artifact's name.
fn topic(file: &str) -> String {
    crate::journal::parse_artifact_name(file)
        .map(|(_, topic, _)| topic)
        .unwrap_or_else(|| file.to_string())
}

fn short_item_ref(reference: &crate::journal::series::ItemRef) -> String {
    match &reference.project {
        Some(project) => format!("{project}::{}:{}", topic(&reference.series), reference.item),
        None => format!("{}:{}", topic(&reference.series), reference.item),
    }
}

/// The stage an item's line shows: `waiting` for an open item that waits on
/// a question, `blocked` when prerequisites or wave barriers hold it,
/// `claimed` for an unlinked open item held by an advisory lane or source
/// claim, else its stage.
fn shown(row: &ItemRow) -> &'static str {
    match row.stage {
        "open" if row.waiting.is_some() => "waiting",
        "open" if !row.blocked_by.is_empty() => "blocked",
        "open" if row.claimed.is_some() => "claimed",
        stage => stage,
    }
}

/// The mark that stands for a stage, and the colour the mark and the stage
/// take. A linked item's mark fills as its change moves on.
fn mark(stage: &str) -> (&'static str, &'static str) {
    match stage {
        "waiting" => ("?", YELLOW),
        "blocked" => ("⊘", DIM),
        "claimed" => ("◈", CYAN),
        "integrated" | "done" => ("✓", GREEN),
        "opened" => ("◔", YELLOW),
        "snapshotted" => ("◑", YELLOW),
        "verified" => ("◕", YELLOW),
        "reviewed" => ("●", YELLOW),
        "open" => ("○", DIM),
        "dropped" => ("×", DIM),
        "split" => ("÷", DIM),
        "transferred" => ("↦", DIM),
        "closed" => ("×", RED),
        _ => ("?", RED),
    }
}

/// How many of `cells` each part takes, in proportion. A part with any share
/// keeps at least one cell, so the bar is full only when one part is all
/// there is. With nothing to share, every cell is the last part's.
fn cells(parts: [usize; 3], cells: usize) -> [usize; 3] {
    let total: usize = parts.iter().sum();
    if total == 0 {
        return [0, 0, cells];
    }
    let mut taken = parts.map(|part| part * cells / total);
    let mut by_remainder = [0, 1, 2];
    by_remainder.sort_by_key(|&part| std::cmp::Reverse(parts[part] * cells % total));
    let spare = cells - taken.iter().sum::<usize>();
    for &part in by_remainder.iter().take(spare) {
        taken[part] += 1;
    }
    for part in 0..3 {
        if parts[part] > 0 && taken[part] == 0 {
            let widest = (0..3).max_by_key(|&other| taken[other]).unwrap_or(part);
            taken[widest] -= 1;
            taken[part] = 1;
        }
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::series::SinceStart;

    fn look(color: bool, width: Option<usize>) -> Look {
        Look { color, width }
    }

    fn now() -> DateTime<Utc> {
        "2026-01-02T12:00:00Z".parse().unwrap()
    }

    fn row(id: &str, title: &str, stage: &'static str) -> ItemRow {
        ItemRow {
            id: id.to_string(),
            title: title.to_string(),
            stage,
            change: None,
            project: None,
            project_slug: None,
            verdict: None,
            held_by: None,
            changes_requested_rounds: 0,
            integrated_at: None,
            revision: None,
            dispatch: None,
            waiting: None,
            source: None,
            resolved_by: None,
            claimed: None,
            wave: None,
            depends_on: Vec::new(),
            before_barrier: None,
            readiness: match stage {
                "integrated" | "done" => "complete",
                "dropped" | "split" | "transferred" => "inactive",
                "opened" | "snapshotted" | "verified" | "reviewed" => "in-flight",
                _ => "ready",
            },
            blocked_by: Vec::new(),
            note: None,
            split_into: Vec::new(),
            transferred_to: None,
            transferred_from: None,
            proof_required: false,
            proved: false,
            proved_by: Vec::new(),
            t3_delegates: None,
            last_activity_at: None,
        }
    }

    fn series(items: Vec<ItemRow>) -> SeriesReport {
        let standing = |row: &&ItemRow| !matches!(row.stage, "dropped" | "split" | "transferred");
        let count = |stages: &[&str]| {
            items
                .iter()
                .filter(|row| stages.contains(&row.stage))
                .count()
        };
        let complete = count(&["integrated", "done"]);
        let total = items.iter().filter(standing).count();
        SeriesReport {
            file: "20260102T000000Z-ship-it-progress.md".to_string(),
            title: "Ship it".to_string(),
            follows: None,
            started_at: None,
            retired: None,
            gated_waves: false,
            proof: None,
            waves: Vec::new(),
            related: Vec::new(),
            counts: Counts {
                items: total,
                complete,
                integrated: count(&["integrated"]),
                done: count(&["done"]),
                in_flight: count(&["opened", "snapshotted", "verified", "reviewed"]),
                open: count(&["open"]),
                ready: items.iter().filter(|row| row.readiness == "ready").count(),
                blocked: items
                    .iter()
                    .filter(|row| row.readiness == "blocked")
                    .count(),
                claimed: items.iter().filter(|row| row.claimed.is_some()).count(),
                closed: count(&["closed"]),
                waiting: items.iter().filter(|row| row.waiting.is_some()).count(),
                percent: (total > 0).then(|| complete * 100 / total),
                since_start: SinceStart {
                    declared: total,
                    added: 1,
                    ..SinceStart::default()
                },
            },
            last_integration: None,
            last_activity_at: None,
            items,
        }
    }

    fn sample() -> SeriesReport {
        let mut landed = row("i1", "Lay the keel", "integrated");
        landed.change = Some("keel-abc123".to_string());
        landed.integrated_at = Some("2026-01-02T09:00:00Z".to_string());
        landed.revision = Some("0123456789abcdef".to_string());
        let mut moving = row("i2", "Raise the mast", "reviewed");
        moving.change = Some("mast-def456".to_string());
        moving.verdict = Some("approved");
        let mut noted = row("i3", "Paint", "done");
        noted.note = Some("two coats were enough for the whole of the hull".to_string());
        series(vec![landed, moving, noted, row("i10", "Launch", "open")])
    }

    fn drawn(look: Look, series: &SeriesReport) -> String {
        let mut view = View::new(look, now());
        view.series(series);
        view.finish()
    }

    /// The view of a series, unpainted, is these lines: the bar's cells in
    /// proportion, each stage after an aligned title, the open item bare,
    /// the note under its title. Rejects a view that drops an item, shows a
    /// stage the report does not hold, or pads a line with trailing space.
    #[test]
    fn a_series_draws_its_bar_and_one_line_per_item() {
        let text = drawn(look(false, None), &sample());
        assert_eq!(
            text,
            "\
Ship it
██████████▒▒▒▒▒░░░░░  2 of 4 · 50%   1 in flight · 1 open
ship-it · 1 added since the start

  ✓ i1   Lay the keel    integrated  01234567 · 3h ago
  ● i2   Raise the mast  reviewed    approved · mast-def456
  ✓ i3   Paint           done
         two coats were enough for the whole of the hull
  ○ i10  Launch"
        );
        assert!(text.lines().all(|line| line == line.trim_end()));
    }

    /// Colour paints the same text and adds nothing else. Rejects a painted
    /// view whose words or alignment differ from the unpainted one.
    #[test]
    fn colour_only_paints_the_text() {
        let painted = drawn(look(true, None), &sample());
        assert!(painted.contains("\x1b[32m✓\x1b[0m"), "{painted:?}");
        let mut stripped = String::new();
        let mut rest = painted.as_str();
        while let Some(start) = rest.find("\x1b[") {
            stripped.push_str(&rest[..start]);
            rest = &rest[start..];
            rest = &rest[rest.find('m').unwrap() + 1..];
        }
        stripped.push_str(rest);
        assert_eq!(stripped, drawn(look(false, None), &sample()));
    }

    /// A note wraps under its title at the terminal's width. Rejects a note
    /// that runs past the edge and returns to the first column.
    #[test]
    fn a_note_wraps_beside_its_indent() {
        let text = drawn(look(false, Some(40)), &sample());
        let note: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("         "))
            .collect();
        assert_eq!(
            note,
            [
                "         two coats were enough for the",
                "         whole of the hull"
            ]
        );
    }

    /// Every part with a share shows in the bar and the cells sum to its
    /// width. Rejects a bar that reads complete while an item is open, and
    /// one that hides the single item in flight among many.
    #[test]
    fn the_bar_keeps_a_cell_for_every_part_that_has_a_share() {
        assert_eq!(cells([4, 1, 3], 20), [10, 3, 7]);
        assert_eq!(cells([99, 0, 1], 20), [19, 0, 1]);
        assert_eq!(cells([0, 1, 99], 20), [0, 1, 19]);
        assert_eq!(cells([5, 0, 0], 20), [20, 0, 0]);
        assert_eq!(cells([0, 0, 0], 20), [0, 0, 20]);
        for parts in [[1, 1, 1], [7, 2, 4], [1, 30, 2]] {
            assert_eq!(cells(parts, 20).iter().sum::<usize>(), 20, "{parts:?}");
        }
    }

    /// A title wider than its column continues under itself with the stage
    /// on its first line, and a dropped item stays in the list and outside
    /// the bar. Rejects a cut title and a stage pushed out of its column.
    #[test]
    fn a_long_title_continues_under_itself() {
        let long = "word ".repeat(20);
        let mut dropped = row("i2", "Lose", "dropped");
        dropped.note = Some("out of scope".to_string());
        let text = drawn(
            look(false, None),
            &series(vec![row("i1", long.trim(), "done"), dropped]),
        );
        let first = "word ".repeat(11);
        let second = "word ".repeat(9);
        let rows: Vec<&str> = text.lines().skip(4).collect();
        assert_eq!(
            rows,
            [
                format!("  ✓ i1  {}    done", first.trim()),
                format!("        {}", second.trim()),
                format!("  × i2  Lose{}  dropped", " ".repeat(52)),
                "        out of scope".to_string(),
            ]
        );
        assert!(text.contains("1 of 1 · 100%"), "{text}");
    }

    /// A retired series names the artifact recorded as resolving it, and a
    /// time yet to come prints as recorded. Rejects a view that calls every
    /// retirement a supersession, and an age that reads a future time as
    /// just past.
    #[test]
    fn retirement_and_future_times_print_only_what_is_recorded() {
        let mut retired = series(vec![row("i1", "Keep", "done")]);
        retired.retired = Some(crate::journal::series::Retirement {
            at: "2026-01-01T12:00:00Z".to_string(),
            by: Some("20260101T000000Z-ship-it-decision.md".to_string()),
        });
        let text = drawn(look(false, None), &retired);
        assert!(
            text.contains("ship-it · retired 24h ago by 20260101T000000Z-ship-it-decision.md"),
            "{text}"
        );
        assert!(!text.contains("superseded"), "{text}");

        let mut ahead = row("i1", "Keep", "integrated");
        ahead.integrated_at = Some("2031-05-06T07:08:09Z".to_string());
        let text = drawn(look(false, None), &series(vec![ahead]));
        assert!(text.contains("integrated  2031-05-06T07:08:09Z"), "{text}");
        assert!(!text.contains("just now"), "{text}");

        let view = View::new(
            look(false, None),
            "2026-01-02T11:59:59.500Z".parse().unwrap(),
        );
        assert_eq!(view.age("2026-01-02T12:00:00Z"), "2026-01-02T12:00:00Z");
        assert_eq!(view.age("2026-01-02T11:59:59Z"), "just now");
    }

    fn waiting(heading: Option<&str>) -> Option<super::super::reader::Waiting> {
        Some(super::super::reader::Waiting {
            file: "20260102T000000Z-store-discussion.md".to_string(),
            question: "q1".to_string(),
            heading: heading.map(str::to_string),
        })
    }

    /// The facts a row carries beyond its stage, drawn: a change of another
    /// project as `<project>::<change>`; an open item that waits as `?` and
    /// `waiting` with its question's heading under the title; a linked item
    /// that waits keeping its stage with `waiting` beside it; a dispatch as
    /// `dispatched to <subject> <age>`, `unbound` while no session is bound;
    /// and the bar counting the waiting items. Colour adds nothing to these
    /// words. Rejects a foreign change printed without its project, a wait
    /// that replaces a linked stage or hides on an open item, a dispatch
    /// that drops whether it is bound, and colour that changes the text.
    #[test]
    fn row_facts_beyond_the_stage_are_drawn_in_words() {
        let mut held = row("i1", "Decide the store", "open");
        held.waiting = waiting(Some("Which store holds the cache?"));
        let mut remote = row("i2", "Remote slice", "snapshotted");
        remote.change = Some("slice-abc123".to_string());
        remote.project = Some("tapes".to_string());
        remote.project_slug = Some("home-tapes".to_string());
        remote.waiting = waiting(None);
        remote.dispatch = Some(super::super::reader::Dispatch {
            to: "codex:gpt-5#high".to_string(),
            route: "gpt-5#high via codex".to_string(),
            at: "2026-01-02T11:00:00Z".to_string(),
            bound: false,
        });
        let mut bound = row("i3", "Local slice", "opened");
        bound.change = Some("local-def456".to_string());
        bound.dispatch = Some(super::super::reader::Dispatch {
            to: "gpt-5#high via codex".to_string(),
            route: "gpt-5#high via codex".to_string(),
            at: "2026-01-02T09:00:00Z".to_string(),
            bound: true,
        });
        let report = series(vec![held, remote, bound, row("i4", "Later", "open")]);
        let text = drawn(look(false, None), &report);
        assert_eq!(
            text,
            "\
Ship it
▒▒▒▒▒▒▒▒▒▒░░░░░░░░░░  0 of 4 · 0%   2 in flight · 2 waiting · 2 open
ship-it · 1 added since the start

  ? i1  Decide the store  waiting
        Which store holds the cache?
  ◑ i2  Remote slice      snapshotted  tapes::slice-abc123 · dispatched to codex:gpt-5#high 1h ago, unbound · waiting
        question q1 of 20260102T000000Z-store-discussion.md
  ◔ i3  Local slice       opened       local-def456 · dispatched to gpt-5#high via codex 3h ago
  ○ i4  Later"
        );
        let painted = drawn(look(true, None), &report);
        assert!(painted.contains("\x1b[33m?\x1b[0m"), "{painted:?}");
        let mut stripped = String::new();
        let mut rest = painted.as_str();
        while let Some(start) = rest.find("\x1b[") {
            stripped.push_str(&rest[..start]);
            rest = &rest[start..];
            rest = &rest[rest.find('m').unwrap() + 1..];
        }
        stripped.push_str(rest);
        assert_eq!(stripped, text);
    }

    /// A narrow terminal narrows the title column, so the stage and a short
    /// detail still fit its width. Rejects an item line wider than the
    /// terminal while its title has room to continue below.
    #[test]
    fn a_narrow_terminal_narrows_the_title_column() {
        let mut landed = row("i1", &"word ".repeat(12), "integrated");
        landed.title = landed.title.trim().to_string();
        landed.integrated_at = Some("2026-01-02T09:00:00Z".to_string());
        landed.revision = Some("0123456789abcdef".to_string());
        let text = drawn(look(false, Some(72)), &series(vec![landed]));
        let rows: Vec<&str> = text.lines().skip(4).collect();
        assert_eq!(rows.len(), 2, "{text}");
        assert!(rows[0].ends_with("integrated  01234567 · 3h ago"), "{text}");
        assert!(rows.iter().all(|row| row.chars().count() <= 72), "{text}");
    }

    /// Pre-change claims, resolving artifacts (`done --by`), and open-source
    /// drift all surface distinctly without altering unpainted text under
    /// colour. Rejects a claimed item drawn as bare open, a drift flag
    /// silently omitted, or colour changing words.
    #[test]
    fn journal_links_and_pre_change_claims_draw_cleanly() {
        let mut claimed = row("i1", "Profile startup", "open");
        claimed.claimed = Some(super::super::reader::PreChangeClaim {
            via: "lane",
            owner: "codex sess-1".to_string(),
            at: "2026-01-02T11:30:00Z".to_string(),
            lane: Some("startup-probe".to_string()),
            expires_at: None,
        });
        let mut resolved = row("i2", "Audit cache", "done");
        resolved.resolved_by = Some(crate::journal::series::ResolvedBy {
            kind: "conclusion".to_string(),
            target: "20260102T000000Z-cache-audit-conclusion.md".to_string(),
        });
        resolved.source = Some(super::super::reader::SourceStatus {
            project: None,
            project_slug: None,
            file: "20260101T000000Z-cache-audit-todo.md".to_string(),
            status: "open",
            drift: true,
        });
        let report = series(vec![claimed, resolved]);
        let text = drawn(look(false, None), &report);
        assert!(text.contains("1 claimed"), "{text}");
        assert!(
            text.contains("◈ i1  Profile startup  claimed  claimed by codex sess-1 30m ago (lane startup-probe)"),
            "{text}"
        );
        assert!(
            text.contains(
                "✓ i2  Audit cache      done     by 20260102T000000Z-cache-audit-conclusion.md"
            ),
            "{text}"
        );
        assert!(
            text.contains("source still open: 20260101T000000Z-cache-audit-todo.md"),
            "{text}"
        );

        let painted = drawn(look(true, None), &report);
        assert!(painted.contains("\x1b[36m◈\x1b[0m"), "{painted:?}");
        let mut stripped = String::new();
        let mut rest = painted.as_str();
        while let Some(start) = rest.find("\x1b[") {
            stripped.push_str(&rest[..start]);
            rest = &rest[start..];
            rest = &rest[rest.find('m').unwrap() + 1..];
        }
        stripped.push_str(rest);
        assert_eq!(stripped, text);
    }

    /// Complete unretired series collapse to one compact line with a retire
    /// hint when `collapse_complete` is enabled, while incomplete series render
    /// in full and `collapse_complete = false` expands everything.
    #[test]
    fn complete_unretired_series_collapses_in_default_list_view() {
        let mut done_series = series(vec![row("i1", "Finished step", "integrated")]);
        done_series.file = "20260101T000000Z-done-work-progress.md".to_string();
        done_series.title = "Done work".to_string();
        let active_series = sample();
        let report = ProgressReport {
            schema: "arc-progress/1",
            journal_dir: "/journal".to_string(),
            series: vec![done_series, active_series],
            related: Vec::new(),
            waiting_on_person: Vec::new(),
        };

        let mut compact = View::new(look(false, None), now());
        compact.project(&report, true);
        let compact_text = compact.finish();
        assert!(
            compact_text.contains(
                "✓ Done work  1 of 1 · 100%  complete — arc progress retire done-work (or pass --all)"
            ),
            "{compact_text}"
        );
        assert!(
            !compact_text.contains("Finished step"),
            "collapsed series should omit per-item rows:\n{compact_text}"
        );
        assert!(
            compact_text.contains("Lay the keel") && compact_text.contains("Launch"),
            "active incomplete series should render in full:\n{compact_text}"
        );

        let mut expanded = View::new(look(false, None), now());
        expanded.project(&report, false);
        let expanded_text = expanded.finish();
        assert!(
            expanded_text.contains("Finished step"),
            "expanded view should list items of complete series:\n{expanded_text}"
        );
        assert!(
            !expanded_text.contains("arc progress retire done-work"),
            "expanded view should not emit collapsed retire hint:\n{expanded_text}"
        );
    }

    /// Retired-candidate series (`0 open` and `0 in flight`, including
    /// `closed > 0` and `items == 0`) collapse into a separated `ready to
    /// retire` section after active series, and multi-series compact listings
    /// fold settled rows into a single summary line per active series.
    #[test]
    fn retire_candidates_separate_and_multi_series_folds_settled_rows() {
        let mut empty = series(vec![]);
        empty.file = "20260101T000000Z-empty-series-progress.md".to_string();
        empty.title = "Empty series".to_string();

        let mut closed_only = series(vec![
            row("i1", "Landed step", "integrated"),
            row("i2", "Abandoned step", "closed"),
        ]);
        closed_only.file = "20260101T010000Z-closed-only-progress.md".to_string();
        closed_only.title = "Closed only".to_string();

        let mut active_a = series(vec![
            row("i1", "Old done", "done"),
            row("i2", "Old dropped", "dropped"),
            row("i3", "Open A", "open"),
        ]);
        active_a.file = "20260102T010000Z-active-a-progress.md".to_string();
        active_a.title = "Active A".to_string();

        let mut active_b = series(vec![
            row("i1", "Shipped B", "integrated"),
            row("i2", "Open B", "open"),
        ]);
        active_b.file = "20260102T000000Z-active-b-progress.md".to_string();
        active_b.title = "Active B".to_string();

        let report = ProgressReport {
            schema: "arc-progress/1",
            journal_dir: "/journal".to_string(),
            series: vec![empty, active_a, closed_only, active_b],
            related: Vec::new(),
            waiting_on_person: Vec::new(),
        };

        let mut compact = View::new(look(false, None), now());
        compact.project(&report, true);
        let text = compact.finish();

        let pos_a = text.find("Active A").expect(&text);
        let pos_b = text.find("Active B").expect(&text);
        let pos_retire = text.find("── ready to retire (2)").expect(&text);
        let pos_empty = text.find("Empty series").expect(&text);
        let pos_closed = text.find("Closed only").expect(&text);
        assert!(pos_a < pos_b && pos_b < pos_retire, "{text}");
        assert!(pos_retire < pos_empty && pos_retire < pos_closed, "{text}");

        assert!(
            text.contains(
                "Empty series  no items  0 open — arc progress retire empty-series (or pass --all)"
            ),
            "{text}"
        );
        assert!(
            text.contains("Closed only  1 of 2 · 50% · 1 closed  0 open — arc progress retire closed-only (or pass --all)"),
            "{text}"
        );
        assert!(
            !text.contains("Abandoned step") && !text.contains("Landed step"),
            "retire candidates should omit per-item rows:\n{text}"
        );
        assert!(
            text.contains("Open A") && text.contains("Open B"),
            "open items should stay visible:\n{text}"
        );
        assert!(
            !text.contains("Old done")
                && !text.contains("Old dropped")
                && !text.contains("Shipped B"),
            "settled rows should fold when listing multiple active series:\n{text}"
        );
        assert!(
            text.contains(
                "... 2 settled items hidden (1 done, 1 dropped) — pass active-a or --all to show"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "... 1 settled item hidden (1 integrated) — pass active-b or --all to show"
            ),
            "{text}"
        );
    }
}
