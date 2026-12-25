//! Thread and forum post menus, settings and the on-demand member list.

use super::button::{Alert, Button};
use super::channel_menu::ChannelAct;
use super::guild_menu::{dialog, footer, item, level_label, primary, secondary, Row};
use super::server_settings::{choice, ARCHIVE_CHOICES, SLOWMODE};
use crate::app::RustCord;
use crate::i18n::{tr, trf};
use crate::store::Store;
use crate::style::{bold, icon, medium};
use discord::model::{channel_kind, permissions::MANAGE_THREADS, Channel, Id, User};
use eframe::egui::{self, pos2, vec2, Align2, Pos2, Rect, Sense, Ui};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Default)]
pub struct ThreadUi {
    dialog: Option<Dialog>,
    roster: Option<Roster>,
    pending_menu: Option<(Id, Pos2)>,
    /// Settings changed from the bell of a thread you hadn't joined: sent
    /// once the join (which Discord web makes first) has gone through.
    pending_settings: Vec<(Id, Value)>,
}

enum Dialog {
    Delete(Id),
    Edit { id: Id, original: Fields, draft: Fields, focus: bool },
}

#[derive(Clone, PartialEq)]
struct Fields {
    name: String,
    slowmode: u32,
    archive: u32,
    tags: Vec<Id>,
}

impl Fields {
    fn new(c: &Channel, parent: Option<&Channel>) -> Self {
        Self {
            name: c.name.clone().unwrap_or_default(),
            slowmode: c.rate_limit_per_user,
            archive: c.thread_metadata.as_ref().and_then(|m| m.auto_archive_duration).or_else(|| parent.and_then(|p| p.default_auto_archive_duration)).unwrap_or(4320),
            tags: c.applied_tags.clone(),
        }
    }

    // Compare to the opening snapshot so an unrelated gateway edit survives.
    fn patch(&self, original: &Self, manage: bool) -> Value {
        let mut patch = json!({});
        if self.name.trim() != original.name.trim() {
            patch["name"] = json!(self.name.trim());
        }
        if manage && self.slowmode != original.slowmode {
            patch["rate_limit_per_user"] = json!(self.slowmode);
        }
        if self.archive != original.archive {
            patch["auto_archive_duration"] = json!(self.archive);
        }
        if self.tags.len() != original.tags.len() || self.tags.iter().any(|id| !original.tags.contains(id)) {
            patch["applied_tags"] = json!(self.tags);
        }
        patch
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ThreadAct {
    Join(bool),
    Archive(bool),
    Lock(bool),
    Pin(bool),
    /// A private thread's "Anyone can invite".
    Invitable(bool),
    /// Put a forum tag on the post, or take it off.
    Tag(Id),
    Edit,
    Delete,
}

/// The most tags a forum post can carry.
const MAX_TAGS: usize = 5;

fn rights(c: &Channel, me: Option<Id>, perms: u64) -> (bool, bool) {
    let manage = perms & MANAGE_THREADS != 0;
    let edit = manage || (!c.locked() && me.is_some() && me == c.owner_id);
    (manage, edit)
}

impl RustCord {
    pub(super) fn is_thread(&self, id: Id) -> bool {
        self.store.channels.get(&id).is_some_and(|c| channel_kind::is_thread(c.kind))
    }

    pub(super) fn is_post(&self, id: Id) -> bool {
        self.store.channels.get(&id).and_then(|c| c.parent_id).and_then(|p| self.store.channels.get(&p)).is_some_and(|p| channel_kind::is_forum(p.kind))
    }

    fn thread_rights(&self, c: &Channel) -> (bool, bool) {
        rights(c, self.store.me_id(), self.store.channel_perms(c).unwrap_or(0))
    }

    /// Follow a forum post from its bar (Discord's "Forum Toolbar"), or
    /// stop following it.
    pub(super) fn follow_post(&mut self, id: Id, follow: bool) {
        let method = if follow { Method::POST } else { Method::DELETE };
        self.api(&format!("thread-ui:change:{id}"), method, format!("/channels/{id}/thread-members/@me?location=Forum%20Toolbar"), None);
    }

    pub(super) fn thread_options(&mut self, ui: &mut Ui, id: Id) {
        let open = self.channel_menu.is_some_and(|m| m.0 == id);
        let r = super::chat::header_icon(ui, &self.theme, icon::MORE, open, tr("More"));
        if r.clicked() {
            self.open_channel_menu(id, r.rect.left_bottom());
        }
    }

    pub(super) fn thread_header_menu(&mut self, ui: &Ui, id: Id, rect: Rect) {
        if ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.secondary_clicked()) {
            self.open_channel_menu(id, ui.input(|i| i.pointer.interact_pos()).unwrap_or(rect.center()));
        }
    }

    // A system message can name an older thread missing from the gateway snapshot.
    pub(super) fn open_thread_menu(&mut self, id: Id, pos: Pos2) {
        if self.is_thread(id) {
            self.open_channel_menu(id, pos);
        } else {
            self.thread_ui.pending_menu = Some((id, pos));
            self.api(&format!("thread-ui:menu:{id}"), Method::GET, format!("/channels/{id}"), None);
        }
    }

    /// The level the thread's Notification Settings shows: its member
    /// flags, else what it follows.
    pub(super) fn thread_level(&self, id: Id) -> u8 {
        self.store.notify_level_for(id)
    }

    pub(super) fn thread_menu_rows(&self, c: &Channel) -> Vec<Row<ChannelAct>> {
        use ChannelAct::Thread;
        use ThreadAct::*;
        let id = c.id;
        let (manage, edit) = self.thread_rights(c);
        let post = self.is_post(id);
        let label = |thread: &'static str, forum: &'static str| if post { forum } else { thread };
        let joined = self.store.joined_threads.contains(&id);
        let mut rows = vec![
            Row::Item {
                glyph: None,
                label: tr("Mark As Read").into(),
                sub: None,
                act: ChannelAct::MarkRead,
                danger: false,
                enabled: self.store.is_unread(id) || self.store.mentions(id) > 0,
            },
            Row::Sep,
        ];
        if !c.guild_id.is_some_and(|g| self.store.lurking.contains(&g)) {
            if !c.archived() || joined {
                let action = if joined { label("Leave Thread", "Unfollow Post") } else { label("Join Thread", "Follow Post") };
                rows.push(item(None, action, Thread(Join(!joined))));
                rows.push(Row::Sep);
            }
            // (Discord web greys both out until you've joined: they're your
            // membership's settings.)
            if joined {
                rows.push(self.mute_row(id, label("Mute Thread", "Mute Post"), label("Unmute Thread", "Unmute Post")));
                let level = self.thread_level(id);
                let levels = (0..=2).map(|n| Row::Radio { label: tr(level_label(n)).into(), sub: None, on: n == level, act: ChannelAct::Notify(n) }).collect();
                rows.push(Row::Sub { glyph: None, label: tr("Notification Settings").into(), sub: Some(tr(level_label(level)).into()), rows: levels });
            } else {
                let mute = label("Mute Thread", "Mute Post");
                rows.push(Row::Item { glyph: None, label: tr(mute).into(), sub: None, act: ChannelAct::Unmute, danger: false, enabled: false });
                rows.push(Row::Item { glyph: None, label: tr("Notification Settings").into(), sub: None, act: ChannelAct::Notify(1), danger: false, enabled: false });
            }
            rows.push(Row::Sep);
        }
        rows.push(item(None, "Copy Link", ChannelAct::CopyLink));
        if edit {
            rows.push(Row::Sep);
            let archive = if c.archived() { label("Open Thread", "Open Post") } else { label("Close Thread", "Close Post") };
            rows.push(item(None, archive, Thread(Archive(!c.archived()))));
            if manage {
                let lock = if c.locked() { label("Unlock Thread", "Unlock Post") } else { label("Lock Thread", "Lock Post") };
                rows.push(item(None, lock, Thread(Lock(!c.locked()))));
                if post {
                    let pinned = c.flags & Channel::FLAG_PINNED != 0;
                    rows.push(item(None, if pinned { "Unpin Post" } else { "Pin Post" }, Thread(Pin(!pinned))));
                }
                if c.kind == channel_kind::PRIVATE_THREAD {
                    let on = c.thread_metadata.as_ref().and_then(|m| m.invitable).unwrap_or(true);
                    rows.push(Row::Check { glyph: None, label: tr("Anyone can invite").into(), on, act: Thread(Invitable(!on)) });
                }
            }
            rows.push(Row::Sep);
            rows.push(item(None, label("Edit Thread", "Edit Post"), Thread(Edit)));
            // Discord's "Edit Tags": the forum's tags, up to five on a post.
            let tags = c.parent_id.and_then(|p| self.store.channels.get(&p)).map(|p| p.available_tags.as_slice()).unwrap_or_default();
            if post && !tags.is_empty() && !(c.archived() && c.locked()) {
                let checks = tags.iter().map(|tag| Row::Check { glyph: None, label: tag.name.clone(), on: c.applied_tags.contains(&tag.id), act: Thread(Tag(tag.id)) }).collect();
                rows.push(Row::Sub { glyph: None, label: tr("Edit Tags").into(), sub: None, rows: checks });
            }
            if manage {
                rows.push(Row::Item { glyph: None, label: label("Delete Thread", "Delete Post").into(), sub: None, act: Thread(Delete), danger: true, enabled: true });
            }
        }
        rows.push(Row::Sep);
        rows.push(item(Some(icon::ID), "Copy Thread ID", ChannelAct::CopyId));
        rows
    }

    pub(super) fn thread_action(&mut self, id: Id, action: ThreadAct) {
        let Some(c) = self.store.channels.get(&id).filter(|c| channel_kind::is_thread(c.kind)) else { return };
        let (manage, edit) = self.thread_rights(c);
        let path = format!("/channels/{id}");
        let tag = format!("thread-ui:change:{id}");
        match action {
            ThreadAct::Join(join) => {
                // (As Discord web: POST to join, DELETE to leave, saying where from.)
                let method = if join { Method::POST } else { Method::DELETE };
                self.api(&tag, method, format!("{path}/thread-members/@me?location=Context%20Menu"), None);
            }
            ThreadAct::Archive(on) if edit => {
                self.api(&tag, Method::PATCH, path, Some(json!({"archived": on})));
            }
            ThreadAct::Lock(on) if manage => {
                // Discord temporarily reopens a closed thread before changing its lock.
                if c.archived() {
                    let body = if on { json!({"archived": false}) } else { json!({"archived": false, "locked": false}) };
                    self.api(&format!("thread-ui:relock:{id}:{on}"), Method::PATCH, path, Some(body));
                } else {
                    self.api(&tag, Method::PATCH, path, Some(json!({"locked": on, "archived": false})));
                }
            }
            ThreadAct::Pin(on) if manage && self.is_post(id) => {
                let flags = if on { c.flags | Channel::FLAG_PINNED } else { c.flags & !Channel::FLAG_PINNED };
                let mut patch = json!({"flags": flags});
                if on && c.archived() {
                    patch["archived"] = json!(false);
                }
                self.api(&tag, Method::PATCH, path, Some(patch));
            }
            ThreadAct::Invitable(on) if manage && c.kind == channel_kind::PRIVATE_THREAD => {
                self.api(&tag, Method::PATCH, path, Some(json!({"invitable": on})));
            }
            ThreadAct::Tag(id) if edit && self.is_post(c.id) => {
                let mut tags = c.applied_tags.clone();
                if let Some(at) = tags.iter().position(|t| *t == id) {
                    tags.remove(at);
                } else if tags.len() < MAX_TAGS {
                    tags.push(id);
                } else {
                    return;
                }
                self.api(&tag, Method::PATCH, path, Some(json!({"applied_tags": tags})));
            }
            ThreadAct::Edit if edit => {
                let draft = Fields::new(c, c.parent_id.and_then(|p| self.store.channels.get(&p)));
                self.thread_ui.dialog = Some(Dialog::Edit { id, original: draft.clone(), draft, focus: true });
            }
            ThreadAct::Delete if manage => self.thread_ui.dialog = Some(Dialog::Delete(id)),
            _ => {}
        }
    }

    /// Save your membership settings of thread `id` (Discord web's
    /// setNotificationSettings): a thread you haven't joined is joined first,
    /// from the bell.
    pub(super) fn save_thread_settings(&mut self, id: Id, body: Value) {
        if self.store.joined_threads.contains(&id) {
            self.api("thread-ui:settings", Method::PATCH, format!("/channels/{id}/thread-members/@me/settings"), Some(body));
            return;
        }
        let first = !self.thread_ui.pending_settings.iter().any(|(t, _)| *t == id);
        self.thread_ui.pending_settings.push((id, body));
        if first {
            self.api(&format!("thread-ui:bell-join:{id}"), Method::POST, format!("/channels/{id}/thread-members/@me?location=Notifications%20Bell"), None);
        }
    }

    pub(super) fn thread_dialog_open(&self) -> bool {
        self.thread_ui.dialog.is_some()
    }

    pub(super) fn thread_dialog_ui(&mut self, ctx: &egui::Context) {
        if self.thread_ui.pending_menu.is_some() && ctx.input(|i| i.pointer.any_pressed() || i.key_pressed(egui::Key::Escape)) {
            self.thread_ui.pending_menu = None;
        }
        if let Some(r) = &self.thread_ui.roster {
            if (Some(r.id) != self.current_channel && Some(r.id) != self.split_thread()) || !self.is_thread(r.id) {
                self.thread_ui.roster = None;
            }
        }
        let Some(mut view) = self.thread_ui.dialog.take() else { return };
        let id = match &view {
            Dialog::Delete(id) | Dialog::Edit { id, .. } => *id,
        };
        let Some(c) = self.store.channels.get(&id) else { return };
        let (manage, edit) = self.thread_rights(c);
        let post = self.is_post(id);
        let t = &self.theme;
        match &mut view {
            Dialog::Delete(_) if manage => {
                let name = Store::channel_label(c);
                let title = tr(if post { "Delete Post" } else { "Delete Thread" });
                let prompt = if post {
                    "Are you sure you want to delete {name}? All message replies will also be deleted. This cannot be undone."
                } else {
                    "Are you sure you want to delete {name}? This cannot be undone."
                };
                let answer = Alert::new("delete_thread", title, Button::critical("Delete")).subtitle(&trf(prompt, &[("name", &name)])).show(ctx, t, |_| {});
                if answer.confirm {
                    self.api("thread-ui:delete", Method::DELETE, format!("/channels/{id}"), None);
                    return;
                }
                if answer.cancel {
                    return;
                }
            }
            Dialog::Edit { original, draft, focus, .. } if edit => {
                let parent = c.parent_id.and_then(|id| self.store.channels.get(&id));
                let mut save = false;
                let mut cancel = false;
                let closed = dialog(ctx, t, if post { "Edit Post" } else { "Thread Settings" }, None, 392.0, |ui| {
                    let field = |ui: &mut Ui, text| {
                        ui.label(bold(tr(text)).size(14.0).color(t.header_primary));
                    };
                    field(ui, if post { "Post Title" } else { "Thread Name" });
                    let name =
                        super::emoji_field(ui, &mut draft.name, false, |e| e.id(egui::Id::new(("thread_name", id))).desired_width(f32::INFINITY).char_limit(100).margin(vec2(8.0, 6.0)));
                    if std::mem::take(focus) {
                        name.request_focus();
                    }
                    ui.add_space(12.0);
                    field(ui, "Slowmode");
                    ui.add_enabled_ui(manage, |ui| {
                        choice(ui, "thread_slowmode", &mut draft.slowmode, SLOWMODE, |n| format!("{n}s"));
                    });
                    ui.add_space(12.0);
                    field(ui, "Hide After Inactivity");
                    choice(ui, "thread_archive", &mut draft.archive, ARCHIVE_CHOICES, |m| trf("{m} minutes", &[("m", &m)]));
                    let mut required = false;
                    if let Some(forum) = parent.filter(|p| post && !p.available_tags.is_empty()) {
                        if forum.available_tags.iter().any(|tag| manage || !tag.moderated) {
                            ui.add_space(12.0);
                            field(ui, "Tags");
                            crate::ui::scroll::vertical().max_height((ctx.screen_rect().height() - 420.0).clamp(64.0, 212.0)).show(ui, |ui| {
                                super::forum::post_tags(ui, t, forum, manage, &mut draft.tags);
                            });
                        }
                        required = forum.flags & Channel::FLAG_REQUIRE_TAG != 0 && draft.tags.is_empty();
                        if required {
                            ui.label(tr("Posts here need at least one tag."));
                        }
                    }
                    ui.add_space(20.0);
                    let valid = !draft.name.trim().is_empty() && !required && *original != *draft;
                    footer(ui, |ui| {
                        save = ui.add_enabled_ui(valid, |ui| primary(ui, t, "Save Changes")).inner.clicked();
                        cancel = secondary(ui, t, "Cancel").clicked();
                    });
                });
                if save {
                    let patch = draft.patch(original, manage);
                    if patch.as_object().is_some_and(|p| !p.is_empty()) {
                        self.api("thread-ui:edit", Method::PATCH, format!("/channels/{id}"), Some(patch));
                    }
                    return;
                }
                if closed || cancel {
                    return;
                }
            }
            _ => return,
        }
        self.thread_ui.dialog = Some(view);
    }

    pub(super) fn thread_roster_open(&self, id: Id) -> bool {
        self.thread_ui.roster.as_ref().is_some_and(|r| r.id == id)
    }

    pub(super) fn toggle_thread_roster(&mut self, id: Id) {
        if self.thread_roster_open(id) {
            self.thread_ui.roster = None;
            return;
        }
        let Some(guild) = self.store.channels.get(&id).and_then(|c| c.guild_id) else { return };
        let tag = format!("thread-ui:members:{id}:{}", self.ctx.cumulative_pass_nr());
        self.thread_ui.roster = Some(Roster { id, guild, pending: Some(tag.clone()), users: HashSet::new(), removed: HashSet::new(), rows: Vec::new(), dirty: false });
        self.api(&tag, Method::GET, format!("/channels/{id}/thread-members?with_member=true"), None);
        super::slide_members(&self.ctx, true);
    }

    pub(super) fn can_remove_thread_member(&self, id: Id, user: Id) -> bool {
        let Some(c) = self.store.channels.get(&id) else { return false };
        let (manage, edit) = self.thread_rights(c);
        self.thread_ui.roster.as_ref().is_some_and(|r| r.id == id && r.users.contains(&user))
            && !c.archived()
            && Some(user) != self.store.me_id()
            && (manage || (edit && c.kind == channel_kind::PRIVATE_THREAD))
    }

    pub(super) fn remove_thread_member(&mut self, id: Id, user: Id) {
        if self.can_remove_thread_member(id, user) {
            self.api("thread-ui:remove", Method::DELETE, format!("/channels/{id}/thread-members/{user}?location=Context%20Menu"), None);
        }
    }

    pub(crate) fn thread_roster_member_changed(&mut self, d: &Value) {
        let Some(r) = &mut self.thread_ui.roster else { return };
        if Id::from_value(&d["user"]["id"]).is_some_and(|id| r.users.contains(&id)) {
            r.dirty = true;
        }
    }

    pub(crate) fn thread_roster_snapshot(&mut self, d: &Value) {
        let Some(r) = &mut self.thread_ui.roster else { return };
        if Id::from_value(&d["thread_id"]) != Some(r.id) || !d["members"].is_array() {
            return;
        }
        for p in d["presences"].as_array().into_iter().flatten() {
            self.store.presence_update(p);
        }
        r.users.clear();
        r.removed.clear();
        r.load(&mut self.store, &d["members"]);
    }

    pub(crate) fn thread_roster_update(&mut self, d: &Value) {
        let Some(r) = &mut self.thread_ui.roster else { return };
        if Id::from_value(&d["id"]) != Some(r.id) {
            return;
        }
        for member in d["added_members"].as_array().into_iter().flatten() {
            if let Some(id) = r.member(&mut self.store, member) {
                r.removed.remove(&id);
                r.users.insert(id);
                r.dirty = true;
            }
        }
        for id in d["removed_member_ids"].as_array().into_iter().flatten().filter_map(Id::from_value) {
            r.users.remove(&id);
            r.dirty = true;
            if r.pending.is_some() {
                r.removed.insert(id);
            }
        }
    }

    pub(crate) fn thread_response(&mut self, tag: &str, result: Result<Value, String>) {
        if tag.starts_with("thread-ui:members:") {
            let Some(r) = self.thread_ui.roster.as_mut().filter(|r| r.pending.as_deref() == Some(tag)) else { return };
            if let Ok(v) = &result {
                r.load(&mut self.store, v);
            } else {
                self.thread_ui.roster = None;
            }
        } else if let Some(s) = tag.strip_prefix("thread-ui:menu:") {
            let Some((id, pos)) = self.thread_ui.pending_menu.filter(|(id, _)| s.parse::<u64>().ok() == Some(id.0)) else { return };
            self.thread_ui.pending_menu = None;
            if let Ok(v) = &result {
                if !self.store.channels.contains_key(&id) && Id::from_value(&v["id"]) == Some(id) {
                    self.store.upsert_channel(v);
                }
                if self.is_thread(id) {
                    self.open_channel_menu(id, pos);
                }
            }
        } else if let Some(s) = tag.strip_prefix("thread-ui:bell-join:") {
            let id = s.parse::<u64>().ok().map(Id);
            let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.thread_ui.pending_settings).into_iter().partition(|(t, _)| Some(*t) == id);
            self.thread_ui.pending_settings = later;
            if result.is_ok() {
                for (t, body) in now {
                    self.api("thread-ui:settings", Method::PATCH, format!("/channels/{t}/thread-members/@me/settings"), Some(body));
                }
            }
        } else if let Some(s) = tag.strip_prefix("thread-ui:relock:") {
            if let Some((id, lock)) = s.split_once(':').filter(|_| result.is_ok()) {
                self.api("thread-ui:lock", Method::PATCH, format!("/channels/{id}"), Some(json!({"locked": lock == "true", "archived": true})));
            }
        }
        if let Err(e) = result {
            self.toast(trf("Couldn't do that: {e}", &[("e", &e)]), true);
        }
    }

    pub(super) fn thread_roster_ui(&mut self, ui: &mut Ui, id: Id) {
        let Some(r) = self.thread_ui.roster.as_mut().filter(|r| r.id == id) else { return };
        if r.dirty {
            r.rebuild(&self.store);
        }
        let t = &self.theme;
        let guild = r.guild;
        let mut clicked = None;
        ui.add_space(14.0);
        if r.pending.is_some() {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
            return;
        }
        if r.rows.is_empty() {
            ui.label(bold(format!("{} — 0", tr("Members"))).size(14.0).color(t.text_muted));
        }
        let height = super::dense(44.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        crate::ui::scroll::vertical().id_salt(("thread_roster", id)).show_rows(ui, height, r.rows.len(), |ui, range| {
            for row in &r.rows[range] {
                let uid = match row {
                    RosterRow::Heading(title) => {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
                        ui.painter_at(rect).text(rect.left_center() + vec2(16.0, 6.0), Align2::LEFT_CENTER, title, medium(14.0), t.channel_default);
                        continue;
                    }
                    RosterRow::User(uid) => *uid,
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let inner = rect.shrink2(vec2(8.0, 1.0));
                if resp.hovered() {
                    ui.painter().rect_filled(inner, 6.0, t.bg_hover);
                }
                let offline = matches!(self.store.status_of(uid), "offline" | "invisible");
                let opacity = ui.opacity();
                if offline && !resp.hovered() {
                    ui.multiply_opacity(0.3);
                }
                let user = self.store.users.get(&uid);
                let name = user.map_or_else(|| uid.to_string(), |u| self.store.name_in(Some(guild), Some(id), u));
                let av = Rect::from_center_size(pos2(inner.left() + 24.0, inner.center().y), vec2(32.0, 32.0));
                super::paint_avatar(ui, av, user.map(|u| super::avatar_uri(u, 64, resp.hovered())), &name);
                if !offline || resp.hovered() {
                    super::paint_status_dot(ui, av.right_bottom() - vec2(3.0, 3.0), 5.0, self.store.dot_status(uid), t.bg_primary);
                }
                let colour = self
                    .store
                    .members
                    .get(&(guild, uid))
                    .and_then(|m| self.store.role_color(Some(guild), &m.roles))
                    .filter(|_| super::ROLE_COLORS.load(std::sync::atomic::Ordering::Relaxed) == 0)
                    .map(crate::style::rgb)
                    .unwrap_or(t.interactive_normal);
                ui.painter_at(inner).text(pos2(av.right() + 12.0, av.center().y), Align2::LEFT_CENTER, name, medium(16.0), colour);
                ui.set_opacity(opacity);
                if resp.clicked() || resp.secondary_clicked() {
                    clicked = user.map(|u| (u.clone(), resp.secondary_clicked(), resp.interact_pointer_pos().unwrap_or(rect.center())));
                }
            }
        });
        if let Some((user, menu, at)) = clicked {
            if menu {
                self.thread_member_menu(guild, id, user, at);
            } else {
                self.open_profile(user, Some(guild), at - vec2(352.0, 0.0));
            }
        }
    }
}

// A gateway join or leave can arrive before the initial list.
struct Roster {
    id: Id,
    guild: Id,
    pending: Option<String>,
    users: HashSet<Id>,
    removed: HashSet<Id>,
    rows: Vec<RosterRow>,
    dirty: bool,
}

enum RosterRow {
    Heading(String),
    User(Id),
}

impl Roster {
    fn load(&mut self, store: &mut Store, members: &Value) {
        self.pending = None;
        for entry in members.as_array().into_iter().flatten() {
            if let Some(uid) = self.member(store, entry) {
                if !self.removed.contains(&uid) {
                    self.users.insert(uid);
                }
            }
        }
        self.removed.clear();
        self.dirty = true;
    }

    // Discord's ThreadMemberListStore groups by hoisted role, then online and offline.
    fn rebuild(&mut self, store: &Store) {
        self.dirty = false;
        self.rows.clear();
        let roles = store.guilds.get(&self.guild).map_or(&[][..], |g| g.guild.roles.as_slice());
        let mut sorted = Vec::with_capacity(self.users.len());
        for &id in &self.users {
            let group = if matches!(store.status_of(id), "offline" | "invisible") {
                (2, std::cmp::Reverse(0), None)
            } else {
                let role = store.members.get(&(self.guild, id)).and_then(|m| roles.iter().filter(|role| role.hoist && m.roles.contains(&role.id)).max_by_key(|role| role.position));
                role.map_or((1, std::cmp::Reverse(0), None), |r| (0, std::cmp::Reverse(r.position), Some(r.id)))
            };
            let name = store.users.get(&id).map(|u| store.name_in(Some(self.guild), Some(self.id), u).to_lowercase());
            sorted.push((group, name, id));
        }
        sorted.sort_unstable();
        for members in sorted.chunk_by(|a, b| a.0 == b.0) {
            let (kind, _, role) = members[0].0;
            let title = role.and_then(|id| store.role_name(Some(self.guild), id)).unwrap_or_else(|| tr(if kind == 2 { "Offline" } else { "Online" }).to_owned());
            self.rows.push(RosterRow::Heading(format!("{title} — {}", members.len())));
            self.rows.extend(members.iter().map(|m| RosterRow::User(m.2)));
        }
    }

    fn member(&self, store: &mut Store, entry: &Value) -> Option<Id> {
        let m = &entry["member"];
        let id = Id::from_value(&entry["user_id"]).or_else(|| Id::from_value(&m["user"]["id"]))?;
        if m.is_object() {
            store.remember_member(self.guild, m);
            if let Ok(user) = User::deserialize(&m["user"]) {
                if user.id == id && !user.username.is_empty() {
                    store.users.entry(id).or_insert(user);
                }
            }
        }
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_managers_may_edit_a_locked_thread() {
        let mut c = Channel::default();
        assert_eq!(rights(&c, None, 0), (false, false));
        c.owner_id = Some(Id(7));
        assert_eq!(rights(&c, Some(Id(8)), 0), (false, false));
        assert_eq!(rights(&c, Some(Id(7)), 0), (false, true));
        c.thread_metadata = Some(discord::model::ThreadMetadata { locked: true, ..Default::default() });
        assert_eq!(rights(&c, Some(Id(7)), 0), (false, false));
        assert_eq!(rights(&c, Some(Id(8)), MANAGE_THREADS), (true, true));
    }

    #[test]
    fn thread_settings_send_only_changed_fields() {
        let c: Channel = serde_json::from_value(json!({
            "name": "title", "rate_limit_per_user": 15, "applied_tags": ["42", "23"],
            "thread_metadata": {"auto_archive_duration": 60}
        }))
        .unwrap();
        let before = Fields::new(&c, None);
        assert_eq!(before.archive, 60);
        let mut after = before.clone();
        after.tags.reverse();
        assert_eq!(after.patch(&before, true), json!({}));
        after.name = " renamed ".into();
        after.slowmode = 0;
        assert_eq!(after.patch(&before, false), json!({"name": "renamed"}));
        after.tags.clear();
        after.archive = 10080;
        assert_eq!(
            after.patch(&before, true),
            json!({
                "name": "renamed", "rate_limit_per_user": 0, "applied_tags": [], "auto_archive_duration": 10080
            })
        );
    }

    #[test]
    fn roster_load_respects_joins_and_leaves_during_request() {
        let mut store = Store::default();
        let mut r = Roster { id: Id(1), guild: Id(2), pending: Some("loading".into()), users: HashSet::from([Id(3)]), removed: HashSet::from([Id(4)]), rows: vec![], dirty: false };
        r.load(
            &mut store,
            &json!([
                {"user_id":"4"}, {"user_id":"5","member":{"user":{"id":"5","username":"ellie"},"nick":"E"}}
            ]),
        );
        assert_eq!(r.users, HashSet::from([Id(3), Id(5)]));
        assert_eq!(store.users[&Id(5)].username, "ellie");
        assert_eq!(store.members[&(Id(2), Id(5))].nick.as_deref(), Some("E"));
        assert!(r.pending.is_none());
    }
}
