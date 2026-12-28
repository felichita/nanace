//! The open page: loading it, saving its edits, tags and links.

use std::time::Duration;

use gpui_kit::*;

use crate::api::{Edit, Links, Page};
use crate::{Desktop, Route, Status, UNTITLED, wiki};

const SAVE_DELAY: Duration = Duration::from_millis(700);
const MAX_TAGS: usize = 20;

impl Desktop {
    pub fn may_edit(&self) -> bool {
        match (&self.session, &self.page) {
            (Some(session), Some(page)) => !session.client.readonly && session.may_change(&page.team_id, &page.title),
            _ => false,
        }
    }

    /// The page as edited, if it differs from the saved one.
    pub fn unsaved(&self, cx: &App) -> Option<Edit> {
        let page = self.page.as_ref()?;
        if !self.may_edit() {
            return None;
        }
        let title = self.title.read(cx).value().trim().to_owned();
        let title = if title.is_empty() { UNTITLED.to_owned() } else { title };
        let edited = self.markdown(cx);
        let content = if edited == self.baseline {
            page.content.clone()
        } else {
            let (front_matter, _) = wiki::split_front_matter(&page.content);
            let gap = if front_matter.is_empty() || front_matter.ends_with('\n') {
                ""
            } else {
                "\n\n"
            };
            format!("{front_matter}{gap}{edited}")
        };
        let changed = title != page.title || content != page.content || self.tags != page.tags;
        changed.then(|| Edit {
            title,
            content,
            tags: self.tags.clone(),
        })
    }

    pub fn markdown(&self, cx: &App) -> String {
        wiki::unlink_pages(&self.editor.read(cx).source())
    }

    pub fn open(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.route = Route::Page;
        cx.notify();
        if self.pending(cx) {
            if matches!(self.status, Status::Failed(_)) {
                self.show_toast("Your latest edits here were not saved yet", None, cx);
            } else {
                self.open_next = Some(id);
                self.save(window, cx);
            }
            return;
        }
        self.load(id, window, cx);
    }

    /// Replaces the editor with the server's copy of page `id`.
    pub fn load(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.save_timer = None;
        self.open_next = None;
        self.status = Status::Loading;
        self.page = None;
        self.links = Links::default();
        cx.notify();
        // Kept in `save_timer` so that opening another page cancels this one.
        self.save_timer = Some(self.request(
            window,
            cx,
            move |s| {
                let page = s.client.page(s.org(), &id)?;
                // The page is still worth showing without them.
                let links = s.client.links(s.org(), &id).unwrap_or_default();
                Ok((page, links))
            },
            |this, result, window, cx| {
                if let Err(err) = result.and_then(|(page, links)| this.show(page, links, window, cx)) {
                    this.status = Status::Failed(err.into());
                }
                cx.notify();
            },
        ));
    }

    fn show(&mut self, page: Page, links: Links, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        self.title
            .update(cx, |s, cx| s.set_value(page.title.clone(), window, cx));
        let source = wiki::link_pages(wiki::split_front_matter(&page.content).1);
        self.editor.update(cx, |s, cx| s.set_source(&source, cx))?;
        self.tags = page.tags.clone();
        self.page = Some(page);
        self.links = links;
        self.baseline = self.markdown(cx);
        self.status = Status::Idle;
        let readonly = !self.may_edit();
        self.editor.update(cx, |s, cx| s.set_readonly(readonly, cx));
        self.scroll.set_offset(Point::default());
        Ok(())
    }

    pub fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unsaved(cx).is_none() || matches!(self.status, Status::Saving | Status::Failed(_)) {
            return;
        }
        self.save_timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update_in(cx, |this, window, cx| this.save(window, cx)).ok();
        }));
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Saving) {
            return;
        }
        let (Some(session), Some(base), Some(edit)) = (self.session.clone(), self.page.clone(), self.unsaved(cx))
        else {
            return;
        };
        if !session.may_change(&base.team_id, &edit.title) {
            self.open_next = None;
            self.status = Status::Failed("only the teamspace owner can use this title".into());
            cx.notify();
            return;
        }
        self.status = Status::Saving;
        cx.notify();
        let (sent, sent_tags) = (self.markdown(cx), edit.tags.clone());
        self.request(
            window,
            cx,
            move |s| s.client.save(s.org(), &base, &edit),
            move |this, result, window, cx| {
                match result {
                    Ok(page) => this.saved(page, sent, &sent_tags, window, cx),
                    Err(err) => {
                        this.open_next = None;
                        this.status = Status::Failed(err.into());
                    }
                }
                cx.notify();
            },
        )
        .detach();
    }

    fn saved(&mut self, page: Page, sent: String, sent_tags: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let renamed = self.page.as_ref().is_some_and(|p| p.title != page.title);
        // The server may tidy the tags.
        if self.tags == sent_tags {
            self.tags = page.tags.clone();
        }
        self.page = Some(page);
        self.baseline = sent;
        if renamed {
            self.refresh(cx);
        }
        self.status = Status::Saved;
        // Edits typed while the request was in flight.
        if self.unsaved(cx).is_some() {
            self.save(window, cx);
        } else if let Some(next) = self.open_next.take() {
            self.load(next, window, cx);
        }
    }

    /// Edits the server does not have yet.
    pub fn pending(&self, cx: &App) -> bool {
        matches!(self.status, Status::Saving) || self.unsaved(cx).is_some()
    }

    /// Saves pending edits before something that would lose them. True if the
    /// user has to try again after that.
    pub fn save_first(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let pending = self.pending(cx);
        if pending {
            self.save(window, cx);
            self.show_toast("Saving your edits first; try again in a moment", None, cx);
        }
        pending
    }

    pub fn follow_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(title) = wiki::page_title(url) {
            match self.session.as_ref().and_then(|s| s.page_by_title(&title)) {
                Some(id) => self.open(id, window, cx),
                // As in a wiki: a link to a missing page creates it.
                None if self.may_edit() => {
                    let team = self.page.as_ref().map(|p| p.team_id.clone());
                    self.new_page(team, Some(title), window, cx);
                }
                None => self.show_toast(format!("There is no page “{title}” yet"), None, cx),
            }
        } else if ["https://", "http://", "mailto:"].iter().any(|s| url.starts_with(s)) {
            cx.open_url(url);
        }
    }

    /// A plain click opens a link to a page; selecting its text does not.
    pub fn click_page_link(&mut self, up: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(down) = self.pressed.take() else {
            return;
        };
        let moved = up.position - down;
        let still = moved.x.abs() < px(3.) && moved.y.abs() < px(3.);
        if !still || up.button != MouseButton::Left || up.click_count != 1 || up.modifiers.modified() {
            return;
        }
        let link = self.editor.read(cx).link_at(up.position);
        if let Some((_, _, url)) = link.filter(|(_, _, url)| wiki::page_title(url).is_some()) {
            self.follow_link(&url, window, cx);
        }
    }

    pub fn add_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tag = self.new_tag.read(cx).value().trim_matches([',', ' ']).to_lowercase();
        self.new_tag.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value("", window, cx);
            }
        });
        if tag.is_empty() || self.tags.contains(&tag) || self.tags.len() >= MAX_TAGS || !self.may_edit() {
            return;
        }
        self.tags.push(tag);
        self.tags.sort();
        self.schedule_save(window, cx);
        cx.notify();
    }

    pub fn remove_tag(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tags.retain(|t| t != tag);
        self.schedule_save(window, cx);
        cx.notify();
    }

    pub fn close_page(&mut self) {
        self.page = None;
        self.links = Links::default();
        self.save_timer = None;
        self.open_next = None;
        self.status = Status::Idle;
    }
}
