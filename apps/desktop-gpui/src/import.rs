//! Turns Claude Code memory files into nanace pages.
//!
//! A memory file is markdown with front matter (name, description, type,
//! modified) and `[[name]]` links to other memories. Pages get the title from
//! `MEMORY.md`, links rewritten to `[[Title]]`, and a `Source:` footer that
//! identifies the file on later imports, the same as from the Tauri app.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use regex::{Captures, Regex};

use crate::api::{ApiError, Edit, Page};
use crate::dialog::{Dialog, Form, choice, hint, note};
use crate::memory::{self, MemoryProject};
use crate::ui::{icon, palette};
use crate::{Session, connect, icon_button};

const TAG: &str = "claude-memory";
const MAX_TITLE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
struct Note {
    /// `<project label>/<file name>`; identifies the note across imports.
    source: String,
    title: String,
    content: String,
    tags: Vec<String>,
}

#[derive(Default)]
struct Parsed {
    name: String,
    description: String,
    kind: String,
    modified: String,
    body: String,
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

fn parse(text: &str) -> Parsed {
    static FRONT: LazyLock<Regex> = LazyLock::new(|| regex(r"\A---\r?\n((?s:.*?))\r?\n---\r?\n?"));
    static FIELD: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^\s*(\w+):[ \t]*(.*?)\s*$"));
    let (meta, body) = match FRONT.captures(text) {
        Some(found) => (found.get(1).map_or("", |m| m.as_str()), &text[found[0].len()..]),
        None => ("", text),
    };
    let mut parsed = Parsed {
        body: body.trim().to_owned(),
        ..Parsed::default()
    };
    for field in FIELD.captures_iter(meta) {
        let value = field[2].trim();
        let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
        let value = value.strip_suffix(['"', '\'']).unwrap_or(value);
        let slot = match &field[1] {
            "name" => &mut parsed.name,
            "description" => &mut parsed.description,
            "type" => &mut parsed.kind,
            "modified" => &mut parsed.modified,
            _ => continue,
        };
        // The first one counts.
        if slot.is_empty() {
            *slot = value.to_owned();
        }
    }
    parsed.modified = parsed.modified.chars().take(10).collect();
    parsed
}

/// File name -> title, from `- [Title](file.md) — hook` lines of the index.
fn index_titles(index: Option<&str>) -> HashMap<String, String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[([^\]\n]+)\]\(([^)\s]+\.md)\)"));
    LINK.captures_iter(index.unwrap_or_default())
        .map(|link| (link[2].to_owned(), link[1].trim().to_owned()))
        .collect()
}

fn key(name: &str) -> String {
    name.trim().to_lowercase().replace('_', "-")
}

fn humanize(name: &str) -> String {
    static KIND: LazyLock<Regex> = LazyLock::new(|| regex(r"^(feedback|project|user|reference)[-_]"));
    let name = name.strip_suffix(".md").unwrap_or(name);
    let words = KIND.replace(name, "").replace(['-', '_'], " ");
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Untitled memory".to_owned(),
    }
}

/// First clause of the description, if it reads like a title.
fn title_from_description(description: &str) -> Option<String> {
    static CLAUSE: LazyLock<Regex> = LazyLock::new(|| regex(r" \(| — | - |: |; |, |\. "));
    let clause = CLAUSE.splitn(description, 2).next()?.trim();
    (3..=80).contains(&clause.chars().count()).then(|| clause.to_owned())
}

fn tag_for(label: &str) -> String {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| regex(r"[^\p{L}\p{N}._ -]+"));
    let tag: String = OTHER.replace_all(&label.to_lowercase(), "-").chars().take(50).collect();
    if tag.is_empty() { "memory".to_owned() } else { tag }
}

/// The `<label>/<file>` source recorded in a page's footer, if any.
fn source_of(content: &str) -> Option<String> {
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^Source: Claude memory `([^`\n]+)`"));
    SOURCE.captures(content).map(|found| found[1].to_owned())
}

/// Builds pages for the projects; links resolve across all of them.
fn build_notes<'a>(projects: impl Iterator<Item = &'a MemoryProject>) -> Vec<Note> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[\[([^\]\n]+)\]\]"));
    let mut parsed = Vec::new();
    let mut by_name = HashMap::new();
    for project in projects {
        let titles = index_titles(project.index.as_deref());
        for file in &project.files {
            let p = parse(&file.content);
            let stem = file.name.strip_suffix(".md").unwrap_or(&file.name);
            let name = if p.name.is_empty() { stem } else { &p.name };
            let title: String = titles
                .get(&file.name)
                .cloned()
                .or_else(|| title_from_description(&p.description))
                .unwrap_or_else(|| humanize(name))
                .chars()
                .take(MAX_TITLE)
                .collect();
            by_name.insert(key(name), title.clone());
            by_name.insert(key(stem), title.clone());
            parsed.push((project, file, p, title));
        }
    }
    parsed
        .into_iter()
        .map(|(project, file, p, title)| {
            let body = LINK.replace_all(&p.body, |link: &Captures| match by_name.get(&key(&link[1])) {
                Some(target) => format!("[[{target}]]"),
                None => link[0].to_owned(),
            });
            let source = format!("{}/{}", project.label, file.name);
            let mut parts = Vec::new();
            if !p.description.is_empty() {
                parts.push(format!("> {}", p.description));
            }
            if !body.is_empty() {
                parts.push(body.into_owned());
            }
            parts.push("---".to_owned());
            let updated = if p.modified.is_empty() {
                String::new()
            } else {
                format!(", updated {}", p.modified)
            };
            parts.push(format!("Source: Claude memory `{source}`{updated}"));
            let kind = if p.kind.is_empty() { "memory" } else { &p.kind };
            let tags = BTreeSet::from([TAG.to_owned(), tag_for(&project.label), tag_for(kind)]);
            Note {
                source,
                title,
                content: parts.join("\n\n") + "\n",
                tags: tags.into_iter().collect(),
            }
        })
        .collect()
}

/// What the team already has, looked up before the first note is written.
struct Existing {
    by_source: HashMap<String, Page>,
    titles: HashSet<String>,
    /// Memories the user moved to the trash are not brought back.
    trashed: HashSet<String>,
}

fn existing(session: &Session, team: &str, notes: &[Note]) -> Result<Existing, ApiError> {
    let wanted: HashSet<String> = notes.iter().map(|n| n.title.to_lowercase()).collect();
    let pages = || session.pages().filter(|p| p.team_id == team);
    let mut by_source = HashMap::new();
    for page in pages() {
        if !page.tags.iter().any(|t| t == TAG) && !wanted.contains(&page.title.to_lowercase()) {
            continue;
        }
        // A page that went away meanwhile counts as not imported.
        let page = match session.client.page(session.org(), &page.id) {
            Err(ApiError::Status(404, _)) => continue,
            page => page?,
        };
        if let Some(source) = source_of(&page.content) {
            by_source.insert(source, page);
        }
    }
    let trashed = session
        .client
        .trash(session.org())?
        .into_iter()
        .filter(|item| item.team_id == team && item.tags.iter().any(|t| t == TAG))
        .map(|item| item.title.to_lowercase())
        .collect();
    Ok(Existing {
        by_source,
        titles: pages().map(|p| p.title.to_lowercase()).collect(),
        trashed,
    })
}

enum Outcome {
    Created,
    Updated,
    Unchanged,
    InTrash,
}

fn write(session: &Session, team: &str, note: &Note, known: &mut Existing, update: bool) -> Result<Outcome, ApiError> {
    if let Some(page) = known.by_source.get(&note.source) {
        let mut tags = page.tags.clone();
        tags.sort();
        let same = page.content == note.content && page.title == note.title && tags == note.tags;
        if same || !update {
            return Ok(Outcome::Unchanged);
        }
        let edit = Edit {
            title: note.title.clone(),
            content: note.content.clone(),
            tags: note.tags.clone(),
        };
        session.client.save(session.org(), page, &edit)?;
        return Ok(Outcome::Updated);
    }
    if known.trashed.contains(&note.title.to_lowercase()) {
        return Ok(Outcome::InTrash);
    }
    let mut title = note.title.clone();
    if known.titles.contains(&title.to_lowercase()) {
        let label = note.source.split('/').next().unwrap_or_default();
        title = format!("{title} ({label})").chars().take(MAX_TITLE).collect();
    }
    session
        .client
        .create(session.org(), team, &title, &note.content, &note.tags)?;
    known.titles.insert(title.to_lowercase());
    Ok(Outcome::Created)
}

#[derive(Default)]
struct Summary {
    created: usize,
    updated: usize,
    unchanged: usize,
    in_trash: usize,
    failed: Vec<String>,
}

impl Summary {
    fn text(&self) -> String {
        let mut text = format!(
            "Imported {} new, updated {}, {} already up to date",
            self.created, self.updated, self.unchanged
        );
        if self.in_trash > 0 {
            text += &format!(", {} skipped because they are in Trash", self.in_trash);
        }
        if !self.failed.is_empty() {
            text += &format!(". {} failed: {}", self.failed.len(), self.failed.join("; "));
        }
        text + "."
    }
}

pub struct ImportDialog {
    form: Form,
    projects: Option<Arc<Vec<MemoryProject>>>,
    selected: HashSet<String>,
    expanded: Option<String>,
    filter: Entity<InputState>,
    /// Index into the teams the user can write to.
    team: usize,
    update: bool,
    progress: Option<(usize, usize)>,
    summary: Option<Summary>,
    _subscription: Subscription,
}

impl Dialog for ImportDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl ImportDialog {
    pub fn new(form: Form, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter projects"));
        let subscription = cx.observe(&filter, |_, _, cx| cx.notify());
        let mut this = Self {
            form,
            projects: None,
            selected: HashSet::new(),
            expanded: None,
            filter,
            team: 0,
            update: false,
            progress: None,
            summary: None,
            _subscription: subscription,
        };
        this.load(
            cx,
            |_| memory::scan(&connect::home()).map_err(ApiError::Transport),
            |this, projects, _| this.projects = Some(Arc::new(projects)),
        );
        this
    }

    fn teams(&self) -> Vec<(String, SharedString)> {
        let session = &self.form.session;
        let teams = session.ws.teams.iter().map(|(team, _)| team);
        teams
            .filter(|t| session.may_write(&t.id))
            .map(|t| (t.id.clone(), t.name.clone().into()))
            .collect()
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let (Some(projects), Some((team, _))) = (self.projects.clone(), self.teams().get(self.team).cloned()) else {
            return;
        };
        let session = self.form.session.clone();
        // Built together so links resolve across the chosen projects.
        let notes = Arc::new(build_notes(projects.iter().filter(|p| self.selected.contains(&p.id))));
        let update = self.update;
        self.summary = None;
        self.progress = Some((0, notes.len()));
        let task = cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            let known = background.spawn({
                let (session, team, notes) = (session.clone(), team.clone(), notes.clone());
                async move {
                    session.client.writable()?;
                    existing(&session, &team, &notes)
                }
            });
            let mut known = known.await.map_err(|err| err.to_string())?;
            let mut summary = Summary::default();
            for ix in 0..notes.len() {
                let (session, team, notes) = (session.clone(), team.clone(), notes.clone());
                let title = notes[ix].title.clone();
                let written = background.spawn(async move {
                    let outcome = write(&session, &team, &notes[ix], &mut known, update);
                    (known, outcome)
                });
                let (back, outcome) = written.await;
                known = back;
                match outcome {
                    Ok(Outcome::Created) => summary.created += 1,
                    Ok(Outcome::Updated) => summary.updated += 1,
                    Ok(Outcome::Unchanged) => summary.unchanged += 1,
                    Ok(Outcome::InTrash) => summary.in_trash += 1,
                    Err(err) => summary.failed.push(format!("{title} ({err})")),
                }
                this.update(cx, |this, cx| {
                    this.progress = Some((ix + 1, notes_len(&this.progress)));
                    cx.notify();
                })
                .ok();
            }
            Ok(summary)
        });
        self.run_task(cx, task, |this, summary, cx| {
            this.summary = Some(summary);
            this.selected.clear();
            this.form.refresh(cx);
        });
    }

    fn render_project(&self, ix: usize, project: &MemoryProject, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let open = self.expanded.as_ref() == Some(&project.id);
        let (id, toggled) = (project.id.clone(), project.id.clone());
        let count = project.files.len();
        let notes: Vec<Div> = if open {
            build_notes([project].into_iter())
                .into_iter()
                .map(|note| {
                    h_flex()
                        .h(px(24.))
                        .gap_2()
                        .text_size(px(13.))
                        .text_color(colors.ink_2)
                        .child(icon(IconName::FileText, 13., colors.ink_3))
                        .child(div().min_w_0().truncate().child(note.title))
                })
                .collect()
        } else {
            Vec::new()
        };
        v_flex()
            .border_b_1()
            .border_color(colors.line)
            .child(
                h_flex()
                    .h(px(40.))
                    .px_2()
                    .gap_2()
                    .hover(|s| s.bg(colors.hover))
                    .child(
                        icon_button(
                            ("expand", ix),
                            if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.expanded = (this.expanded.as_ref() != Some(&id)).then(|| id.clone());
                            cx.notify();
                        })),
                    )
                    .child(
                        Checkbox::new(("project", ix))
                            .label(project.label.clone())
                            .checked(self.selected.contains(&project.id))
                            .disabled(self.form.busy())
                            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                if *on {
                                    this.selected.insert(toggled.clone());
                                } else {
                                    this.selected.remove(&toggled);
                                }
                                cx.notify();
                            })),
                    )
                    .child(hint(
                        format!("{count} {}", if count == 1 { "note" } else { "notes" }),
                        cx,
                    )),
            )
            .when(open, |el| el.child(v_flex().pb_2().pl(px(42.)).children(notes)))
            .into_any_element()
    }
}

fn notes_len(progress: &Option<(usize, usize)>) -> usize {
    progress.map_or(0, |(_, total)| total)
}

impl Render for ImportDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let busy = self.form.busy();
        let teams = self.teams();
        let intro = div().text_color(colors.ink_2).child(
            "Notes Claude Code saved in ~/.claude/projects/*/memory. Each memory becomes a page; [[links]] between them \
             are kept. Importing again skips notes that are already here.",
        );
        if teams.is_empty() {
            return v_flex().gap_3().child(intro).child(note(
                "You need edit access to a teamspace to import.",
                true,
                cx,
            ));
        }
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let projects = self.projects.clone();
        let rows: Vec<AnyElement> = projects
            .iter()
            .flat_map(|p| p.iter())
            .enumerate()
            .filter(|(_, p)| p.label.to_lowercase().contains(&filter))
            .map(|(ix, p)| self.render_project(ix, p, cx))
            .collect();
        let empty = rows.is_empty();
        let count: usize = projects
            .iter()
            .flat_map(|p| p.iter())
            .filter(|p| self.selected.contains(&p.id))
            .map(|p| p.files.len())
            .sum();
        let label = match count {
            0 => "Import notes".to_owned(),
            1 => "Import 1 note".to_owned(),
            n => format!("Import {n} notes"),
        };
        v_flex()
            .gap_3()
            .child(intro)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_color(colors.ink_2).child("Import into"))
                    .child(choice(
                        "import-team",
                        teams.into_iter().map(|(_, name)| name).collect(),
                        self.team,
                        busy,
                        cx.listener(|this, team: &usize, _, cx| {
                            this.team = *team;
                            cx.notify();
                        }),
                    ))
                    .child(div().ml_auto().w(px(180.)).child(Input::new(&self.filter))),
            )
            .child(
                v_flex()
                    .id("projects")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.line)
                    .children(rows)
                    .when(empty, |el| {
                        let text = if projects.is_none() {
                            "Loading…"
                        } else {
                            "No Claude memory found."
                        };
                        el.child(hint(text, cx).p_4())
                    }),
            )
            .child(
                Checkbox::new("update")
                    .label("Update pages whose memory changed since the last import (overwrites edits made here)")
                    .checked(self.update)
                    .disabled(busy)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.update = *on;
                        cx.notify();
                    })),
            )
            .children(self.form.render_error(cx))
            .children(self.summary.as_ref().map(|s| note(s.text(), !s.failed.is_empty(), cx)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .children(
                        self.progress
                            .filter(|_| busy)
                            .map(|(done, total)| hint(format!("{done} / {total}"), cx).mr_auto()),
                    )
                    .child(
                        Button::new("close-import")
                            .label(if self.summary.is_some() { "Done" } else { "Cancel" })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.form.close(cx))),
                    )
                    .child(
                        Button::new("import")
                            .primary()
                            .label(label)
                            .disabled(busy || count == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{build_notes, humanize, parse, source_of, tag_for, title_from_description};
    use crate::memory::{MemoryFile, MemoryProject};

    fn file(name: &str, content: &str) -> MemoryFile {
        MemoryFile {
            name: name.to_owned(),
            content: content.to_owned(),
        }
    }

    #[test]
    fn notes_get_titles_links_tags_and_a_source() {
        let project = MemoryProject {
            id: "-x-Develop-app".to_owned(),
            label: "app".to_owned(),
            index: Some("- [Deploy steps](project_deploy.md) — how".to_owned()),
            files: vec![
                file(
                    "project_deploy.md",
                    "---\nname: deploy-steps\ndescription: \"How we deploy: slowly\"\nmetadata:\n  type: project\n  \
                     modified: 2026-05-01T10:00:00Z\n---\n\nSee [[no_force_push]] and [[unknown]].\n",
                ),
                file("feedback_no-force-push.md", "---\nname: no-force-push\n---\nNever."),
            ],
        };
        let notes = build_notes([&project].into_iter());
        assert_eq!(notes[0].title, "Deploy steps");
        assert_eq!(
            notes[0].content,
            "> How we deploy: slowly\n\nSee [[No force push]] and [[unknown]].\n\n---\n\nSource: Claude memory \
             `app/project_deploy.md`, updated 2026-05-01\n"
        );
        assert_eq!(notes[0].tags, ["app", "claude-memory", "project"]);
        assert_eq!(notes[1].title, "No force push");
        assert_eq!(notes[1].tags, ["app", "claude-memory", "memory"]);
        for note in &notes {
            assert_eq!(source_of(&note.content).as_ref(), Some(&note.source));
        }
        assert_eq!(source_of("no footer"), None);
    }

    #[test]
    fn files_without_front_matter_are_all_body() {
        let parsed = parse("Just text\n---\nmore");
        assert_eq!(parsed.body, "Just text\n---\nmore");
        assert!(parsed.name.is_empty());
    }

    #[test]
    fn titles_and_tags_read_well() {
        assert_eq!(humanize("reference_grafana-boards.md"), "Grafana boards");
        assert_eq!(humanize("user_.md"), "Untitled memory");
        assert_eq!(
            title_from_description("Use tabs — always, everywhere"),
            Some("Use tabs".to_owned())
        );
        assert_eq!(title_from_description("a: b"), None);
        assert_eq!(tag_for("Team/Apps"), "team-apps");
        assert_eq!(tag_for("Команда"), "команда");
    }
}
