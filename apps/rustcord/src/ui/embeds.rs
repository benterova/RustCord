//! Rich embeds and message components (buttons, select menus and the
//! "Components V2" layout), following Discord's own embed component:
//!
//! * which media an embed shows is decided like Discord's sanitiser (an
//!   article's thumbnail is its big image, a video needs a poster…);
//! * media-only embeds (a bare image, GIF or video link) are drawn inline,
//!   without a card;
//! * a card is at most 516 px of grid + its borders, 8 / 16 / 16 / 12 px
//!   padding, 8 px between parts (16 before media), three inline fields per
//!   row on a 12-column grid, an 80 px thumbnail top-right;
//! * videos with a real file play in RustCord's player, the others
//!   (YouTube, Twitch, SoundCloud…) in the provider's own player once you
//!   press play; Spotify and Apple Music links get their players too.

use super::chat::{fit, spoiler_colors, UiAction};
use super::gif_star::StarGif;
use super::sensitive::Cover;
use crate::app::RustCord;
use crate::style::{bold_font, icon, icon_font, overlay};
use discord::model::{Component, Embed, EmbedMedia, Id, Message, ReactionEmoji, SelectOption};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Frame, Margin, Rect, Response, RichText, Rounding, Sense, Stroke, Ui, Vec2};
use std::collections::HashMap;
use std::sync::Arc;

/// Discord's `.gridContainer` limit; the card adds its 4 + 1 px borders.
const GRID_W: f32 = 516.0;
/// `revealed` keys for spoilered embeds: this + the embed's index.
const SPOILER_KEY: usize = 1_000_000;
/// The external-link glyph (Discord's "open in browser" on players).
const EXTERNAL: &str = "\u{E8A7}";

fn media_url(m: &EmbedMedia) -> String {
    m.proxy_url.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| m.url.clone())
}

/// The picture's address for showing it `w` × `h` points big: Discord's
/// media proxy is asked for a copy that size (as Discord's own client does)
/// instead of the original, which for a link preview or a bot's embed is
/// often a few megapixels: megabytes to download, 10+ MB decoded, and as
/// much again on the GPU, for a picture drawn 400 px (or 80 px) wide.
/// GIFs keep their own file (so they play), as does anything not on the proxy.
fn media_sized(ui: &Ui, m: &EmbedMedia, w: f32, h: f32) -> String {
    media_sized_at(ui.ctx().pixels_per_point(), m, w, h)
}

/// [`media_sized`] at `ppp` pixels per point.
fn media_sized_at(ppp: f32, m: &EmbedMedia, w: f32, h: f32) -> String {
    let url = media_url(m);
    let path = url.split(['?', '#']).next().unwrap_or(&url).to_ascii_lowercase();
    let proxied = url.starts_with("https://media.discordapp.net/") || (url.starts_with("https://images-ext-") && url.contains(".discordapp.net/"));
    if !proxied || path.ends_with(".gif") || url.contains("width=") {
        return url;
    }
    let (pw, ph) = ((w * ppp).ceil().max(1.0) as u32, (h * ppp).ceil().max(1.0) as u32);
    // (Never bigger than the picture is.)
    if m.width.is_some_and(|nw| nw <= pw) && m.height.is_some_and(|nh| nh <= ph) {
        return url;
    }
    format!("{url}{}width={pw}&height={ph}", if url.contains('?') { '&' } else { '?' })
}

fn dims(m: &EmbedMedia, default: (f32, f32)) -> (f32, f32) {
    (m.width.map_or(default.0, |w| w as f32), m.height.map_or(default.1, |h| h as f32))
}

/// Discord only uses media that says how big it is.
fn valid(m: &&EmbedMedia) -> bool {
    m.width.unwrap_or(0) > 0 && m.height.unwrap_or(0) > 0
}

/// Image URL for a component / reaction emoji.
fn emoji_url(e: &ReactionEmoji) -> Option<String> {
    match (e.id, e.name.as_deref()) {
        (Some(id), _) => Some(super::emoji_img(id, e.animated, 48)),
        (None, Some(n)) if !n.is_empty() => Some(crate::emoji::twemoji_url(n)),
        _ => None,
    }
}

/// "Today at 5:51 PM" / "Yesterday at …" / "12/5/26", like Discord's embed
/// footers.
fn footer_time(ts: &str) -> std::rc::Rc<str> {
    crate::dates::cached_iso(ts, crate::dates::Shown::Relative(crate::dates::Relative::Calendar))
}

/// What an embed shows, decided the way Discord's client does.
struct Parts<'a> {
    kind: &'a str,
    image: Option<&'a EmbedMedia>,
    thumbnail: Option<&'a EmbedMedia>,
    video: Option<&'a EmbedMedia>,
    /// The video's still picture.
    poster: Option<String>,
}

impl<'a> Parts<'a> {
    fn of(e: &'a Embed) -> Self {
        let kind = e.kind.as_deref().unwrap_or("rich");
        let (mut image, mut thumbnail) = (None, None);
        // An article's or image's thumbnail is its picture.
        if let Some(t) = e.thumbnail.as_ref().filter(valid) {
            if matches!(kind, "article" | "image") {
                image = Some(t);
            } else {
                thumbnail = Some(t);
            }
        }
        if let Some(i) = e.image.as_ref().filter(valid) {
            image = Some(i);
        }
        let mut poster = thumbnail.map(media_url);
        let mut video = None;
        if let Some(v) = e.video.as_ref() {
            let proxy = v.proxy_url.as_deref().filter(|p| !p.is_empty());
            if let (None, Some(p), true) = (&poster, proxy, valid(&v)) {
                poster = Some(format!("{p}{}format=webp", if p.contains('?') { '&' } else { '?' }));
            }
            let sketchfab = e.provider.as_ref().is_some_and(|p| p.name.to_ascii_lowercase().contains("sketchfab")) || v.url.starts_with("https://sketchfab.com");
            if poster.is_some() && valid(&v) && !sketchfab && (proxy.is_some() || v.url.starts_with("https:")) {
                video = Some(v);
            }
        }
        Self { kind, image, thumbnail, video, poster }
    }

    /// Media with nothing to say around it is drawn without a card.
    fn inline(&self, e: &Embed) -> bool {
        (self.image.is_some() || self.video.is_some()) && (self.kind == "gifv" || self.kind != "rich" && e.author.is_none() && e.title.is_none())
    }

    /// Largest media box: 400 × 300, taller for TikTok and upright YouTube.
    fn max_media(&self, e: &Embed) -> (f32, f32) {
        let provider = e.provider.as_ref().map(|p| p.name.as_str());
        let upright_youtube = self.video.is_some_and(|v| v.height > v.width && (provider == Some("YouTube") || v.url.starts_with("https://www.youtube.com/")));
        if provider == Some("TikTok") || upright_youtube {
            (400.0, 450.0)
        } else {
            (400.0, 300.0)
        }
    }
}

/// Is this embed's link inside a `||spoiler||` of the message?
fn spoilered(m: &Message, e: &Embed) -> bool {
    let Some(url) = e.url.as_deref().filter(|u| !u.is_empty()) else { return false };
    let bare = url.trim_end_matches('/');
    m.content.split("||").skip(1).step_by(2).any(|inside| inside.contains(bare))
}

/// Discord merges embeds that share a URL: the first keeps its place and
/// collects the others' images (a tweet's four pictures). (index, embed,
/// extra images).
fn merged(embeds: &[Embed]) -> Vec<(usize, &Embed, Vec<(usize, &EmbedMedia)>)> {
    let mut out: Vec<(usize, &Embed, Vec<(usize, &EmbedMedia)>)> = Vec::new();
    for (i, e) in embeds.iter().enumerate() {
        if let Some(url) = e.url.as_deref() {
            if let Some(first) = out.iter_mut().find(|(_, f, _)| f.url.as_deref() == Some(url)) {
                if let Some(img) = e.image.as_ref().filter(valid) {
                    first.2.push((i, img));
                }
                continue;
            }
        }
        out.push((i, e, Vec::new()));
    }
    out
}

/// Play a provider's embed (YouTube, Spotify…): in its own player here, or, where
/// web pages can't be shown in this window (Wayland), at its address in the browser.
fn play_provider(key: crate::embed_view::Key, channel: Id, src: String, bg: Color32, url: Option<&str>) -> UiAction {
    match url {
        Some(url) if !crate::embed_view::shows_here() => UiAction::OpenUrl(url.to_string()),
        _ => UiAction::PlayEmbed { key, channel, src, bg },
    }
}

/// Discord's play pill on a video poster (48 px tall, black at 60 %): a
/// play icon and, with `external`, an open-in-browser icon; each dims until
/// hovered. Returns (play clicked, open clicked).
fn play_pill(ui: &mut Ui, center: egui::Pos2, id: egui::Id, play: bool, external: bool) -> (bool, bool) {
    let w = 24.0 + if play { 24.0 } else { 0.0 } + if external { 24.0 } else { 0.0 } + if play && external { 6.0 } else { 0.0 };
    let pill = Rect::from_center_size(center, vec2(w, 48.0));
    ui.painter().rect_filled(pill, 24.0, Color32::from_black_alpha(153));
    let mut x = pill.left() + 12.0;
    let mut clicked = (false, false);
    let button = |ui: &mut Ui, x: f32, glyph: &str, size: f32, key: &str, tip: &str| -> bool {
        let r = Rect::from_min_size(pos2(x, pill.top() + 12.0), vec2(24.0, 24.0));
        let resp = ui.interact(r, id.with(key), Sense::click());
        let color = Color32::WHITE.gamma_multiply(if resp.hovered() { 1.0 } else { 0.6 });
        if key == "play" {
            if resp.hovered() {
                hint_player(ui.ctx());
            }
            play_triangle(ui.painter(), r.center(), size, color);
        } else {
            ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, icon_font(size), color);
        }
        resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr(tip)).clicked()
    };
    if play {
        clicked.0 = button(ui, x, icon::PLAY, 24.0, "play", "Play");
        x += 24.0 + if external { 2.0 } else { 0.0 };
    }
    if external {
        clicked.1 = button(ui, x, EXTERNAL, 18.0, "open", "Open in Browser");
    }
    clicked
}

/// The pointer is on something that opens a provider's player: tell the app
/// (with since when), so it can get the webview ready before the click.
fn hint_player(ctx: &egui::Context) {
    // (High Performance Mode: no webview until the click.)
    if super::high_performance() || !crate::embed_view::shows_here() {
        return;
    }
    let (id, pass, now) = (egui::Id::new("embed_view_warm"), ctx.cumulative_pass_nr(), ctx.input(|i| i.time));
    let since = ctx.data(|d| d.get_temp::<(u64, f64)>(id)).filter(|(p, _)| p + 1 >= pass).map_or(now, |(_, since)| since);
    ctx.data_mut(|d| d.insert_temp(id, (pass, since)));
    // (The app waits for the pointer to rest a moment; nothing else may
    // repaint meanwhile.)
    if now - since < 0.2 {
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

/// A point of Discord's 24 px icon box, drawn `size` big around `c`.
fn icon_pt(c: egui::Pos2, size: f32, x: f32, y: f32) -> egui::Pos2 {
    c + vec2(x - 12.0, y - 12.0) * (size / 24.0)
}

/// Discord's play icon: a filled 15 × 18 triangle with soft corners, 1 px
/// right of the middle of its 24 px box (the icon font only has an outline).
pub(super) fn play_triangle(painter: &egui::Painter, c: egui::Pos2, size: f32, color: Color32) {
    let corners = [icon_pt(c, size, 6.0, 3.0), icon_pt(c, size, 21.0, 12.0), icon_pt(c, size, 6.0, 21.0)];
    let r = 1.75 * size / 24.0;
    let mut points = Vec::with_capacity(15);
    for i in 0..3 {
        let (prev, cur, next) = (corners[(i + 2) % 3], corners[i], corners[(i + 1) % 3]);
        let (a, b) = (cur + (prev - cur).normalized() * r, cur + (next - cur).normalized() * r);
        // Each corner is a small curve from one side to the other.
        for k in 0..=4 {
            let t = k as f32 / 4.0;
            points.push(a.lerp(cur, t).lerp(cur.lerp(b, t), t));
        }
    }
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

/// Discord's pause icon: two bars, 5 × 16, 1 px corners.
fn pause_bars(painter: &egui::Painter, c: egui::Pos2, size: f32, color: Color32) {
    for x in [5.0, 14.0] {
        painter.rect_filled(Rect::from_min_max(icon_pt(c, size, x, 4.0), icon_pt(c, size, x + 5.0, 20.0)), size / 24.0, color);
    }
}

/// Discord's full-screen icon: a bracket in each corner (2 px line, the
/// corner itself rounded).
fn fullscreen_brackets(painter: &egui::Painter, c: egui::Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(2.0 * size / 24.0, color);
    for (fx, fy) in [(false, false), (true, false), (true, true), (false, true)] {
        let at = |x: f32, y: f32| icon_pt(c, size, if fx { 24.0 - x } else { x }, if fy { 24.0 - y } else { y });
        // (3,9) up to (3,6), a quarter circle around (6,6), on to (9,3).
        let mut points = vec![at(3.0, 9.0)];
        for k in 0..=6 {
            let a = std::f32::consts::PI * (1.0 + k as f32 / 12.0);
            points.push(at(6.0 + 3.0 * a.cos(), 6.0 + 3.0 * a.sin()));
        }
        points.push(at(9.0, 3.0));
        for end in [points[0], points[points.len() - 1]] {
            painter.circle_filled(end, stroke.width / 2.0, color);
        }
        painter.add(egui::Shape::line(points, stroke));
    }
}

/// Discord's "SPOILER" tag in the middle of hidden media.
pub(super) fn spoiler_tag(ui: &Ui, rect: Rect, hovered: bool) {
    let g = ui.painter().layout_no_wrap(crate::i18n::tr("Spoiler").to_uppercase(), bold_font(15.0), Color32::WHITE);
    let pill = Rect::from_center_size(rect.center(), g.size() + vec2(24.0, 16.0));
    ui.painter().rect_filled(pill, 20.0, Color32::from_black_alpha(if hovered { 230 } else { 153 }));
    ui.painter().galley(pill.center() - g.size() / 2.0, g, Color32::WHITE);
}

/// A picture as Discord blurs hidden media: a tiny copy from its media
/// proxy, stretched (so no full-size download before it is revealed).
pub(super) fn blurred(url: &str) -> String {
    let base = url.split('#').next().unwrap_or(url);
    format!("{base}{}format=webp&width=24&height=24", if base.contains('?') { '&' } else { '?' })
}

/// Where an embed card's colour bar (or a component container's accent bar)
/// goes, for the card's rectangle `card` and the width of its outline: the
/// shape to fill and the 4 px strip of it that shows. An opaque bar covers
/// the outline beside it, like Discord's left border (from the outline's
/// outer edge, as tall as the outline), instead of leaving the outline
/// showing as a thin line. A see-through one (the no-colour fallback) stays
/// inside the outline, where the two don't add up to a brighter line.
fn embed_bar(card: Rect, outline: f32, opaque: bool) -> (Rect, Rect) {
    let shape = if opaque { card.expand(outline) } else { card };
    (shape, Rect::from_min_size(shape.min, vec2(4.0, shape.height())))
}

/// Paints the bar `embed_bar` places: the card's own rounded shape (corner
/// radius `radius`) cut to its left 4 px, so the bar's corners follow the
/// card's curve (a 4 px wide rectangle can't be rounded more than 2 px).
fn paint_embed_bar(p: &egui::Painter, card: Rect, radius: f32, outline: f32, colour: Color32) {
    let opaque = colour.is_opaque();
    let (shape, strip) = embed_bar(card, outline, opaque);
    p.with_clip_rect(strip).rect_filled(shape, if opaque { radius + outline } else { radius }, colour);
}

impl RustCord {
    /// All of a message's embeds, below its text.
    pub(super) fn embeds_ui(&self, ui: &mut Ui, m: &Message, actions: &mut Vec<UiAction>) {
        let cards = self.discord_setting("render_embeds", true);
        let (me, guild) = (self.store.me_id(), m.guild_id.or_else(|| self.store.channels.get(&m.channel_id).and_then(|c| c.guild_id)));
        // Discord: embeds come off your own messages, and with Manage
        // Messages anyone's; never Clyde's, an ephemeral one's, or a message
        // that would be left with nothing (no text, stickers, components,
        // forward or poll).
        let keeps_something = !m.content.is_empty() || !m.sticker_items.is_empty() || !m.components.is_empty() || !m.message_snapshots.is_empty() || m.poll.is_some();
        let can_suppress = (me == Some(m.author.id) || guild.is_some_and(|g| self.store.has_perm(g, 1 << 13))) && m.author.id != Id(1) && m.flags & 64 == 0 && keeps_something;
        // Discord's accessories box: 2 px above its first item, 4 px between
        // items, 2 px below the last.
        let mut shown = 0usize;
        let mut gap = |ui: &mut Ui| {
            ui.add_space(if shown == 0 && m.attachments.is_empty() && m.sticker_items.is_empty() && m.poll.is_none() { 2.0 } else { 4.0 });
            shown += 1;
        };
        // FakeNitro draws its links as emoji and stickers: not their previews.
        let fake = self.fake_nitro().filter(|o| o.transforms() && !m.embeds.is_empty());
        let mask = self.sensitive_mask(m);
        for (idx, e, extras) in merged(&m.embeds) {
            if e.kind.as_deref() == Some("poll_result") || fake.as_ref().is_some_and(|o| self.fake_nitro_hides_embed(o, m, e)) {
                continue;
            }
            let parts = Parts::of(e);
            let hidden = spoilered(m, e) && !self.spoiler_shown((m.id, SPOILER_KEY + idx));
            // Spotify and Apple Music links are their players.
            let provider = e.provider.as_ref().map(|p| p.name.as_str());
            let music = match (provider, e.url.as_deref()) {
                (Some("Spotify"), Some(url)) if parts.kind == "link" => crate::embed_view::spotify_embed(url).map(|(src, h)| (src, h, 400.0, Color32::from_rgb(0x28, 0x28, 0x28), 12.0)),
                (Some("Apple Music"), Some(url)) if matches!(parts.kind, "article" | "link") => crate::embed_view::apple_music_embed(url).map(|(src, h)| (src, h, 660.0, Color32::from_rgb(0x1c, 0x1c, 0x1e), 10.0)),
                _ => None,
            };
            let sens = self.embed_cover(m, idx, e, mask);
            // (Covered artwork isn't loaded: the card falls through to its cover.)
            if let Some((src, height, max_w, bg, rounding)) = music.filter(|_| cards && !sens.hides()) {
                gap(ui);
                self.music_card(ui, m, idx, e, &parts, src, vec2(ui.available_width().min(max_w), height), bg, rounding, actions);
                continue;
            }
            if parts.inline(e) {
                gap(ui);
                self.inline_media(ui, m, idx, e, &parts, hidden, sens, actions);
                continue;
            }
            let empty = e.title.is_none() && e.description.is_none() && e.fields.is_empty() && e.author.is_none() && e.footer.is_none() && e.provider.is_none() && parts.image.is_none() && parts.thumbnail.is_none() && parts.video.is_none();
            if !cards || empty {
                continue;
            }
            gap(ui);
            // Each merged picture is its own embed, with its own flags.
            let extras: Vec<(&EmbedMedia, Cover)> = extras.into_iter().map(|(k, img)| (img, self.embed_cover(m, k, &m.embeds[k], mask))).collect();
            self.embed_card(ui, m, idx, e, &parts, &extras, hidden, sens, can_suppress, actions);
        }
        if shown > 0 && m.components.is_empty() && m.reactions.is_empty() {
            ui.add_space(2.0);
        }
    }

    /// A media-only embed: the picture, GIF or video itself.
    #[allow(clippy::too_many_arguments)]
    fn inline_media(&self, ui: &mut Ui, m: &Message, idx: usize, e: &Embed, parts: &Parts, hidden: bool, sens: Cover, actions: &mut Vec<UiAction>) {
        let (max_w, max_h) = parts.max_media(e);
        if sens.hides() {
            let Some(media) = parts.video.or(parts.image).or(parts.thumbnail) else { return };
            let (dw, dh) = dims(media, (400.0, 300.0));
            let (w, h) = fit(dw, dh, max_w, max_h);
            self.covered_box(ui, vec2(w, h), 8.0, &sens, true, actions);
            return;
        }
        if sens.shown {
            let r = ui.scope(|ui| self.inline_media(ui, m, idx, e, parts, hidden, Cover::CLEAR, actions)).response.rect;
            self.sensitive_eye(ui, r, &sens.on_video(parts.video.is_some() && parts.kind != "gifv"), actions);
            return;
        }
        if hidden {
            let Some(media) = parts.video.or(parts.image).or(parts.thumbnail) else { return };
            let (dw, dh) = dims(media, (400.0, 300.0));
            let (w, h) = fit(dw, dh, max_w, max_h);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            ui.painter().rect_filled(rect, 8.0, spoiler_colors(&self.theme).0);
            if let Some(still) = parts.poster.clone().or_else(|| parts.image.map(media_url)).filter(|u| u.contains("discordapp.")) {
                egui::Image::new(blurred(&still)).rounding(8.0).paint_at(ui, rect);
            }
            spoiler_tag(ui, rect, resp.hovered());
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(UiAction::Reveal(m.id, SPOILER_KEY + idx));
            }
            return;
        }
        if parts.kind == "gifv" {
            let Some(media) = e.thumbnail.as_ref().or(e.image.as_ref()).or(e.video.as_ref()) else { return };
            let (dw, dh) = dims(media, (400.0, 300.0));
            let (w, h) = fit(dw, dh, max_w, max_h);
            let still = media_sized(ui, media, w, h);
            // GIF embeds are looping MP4 clips: play the decoded frames
            // (still thumbnail until they're ready). Real GIFs play as GIFs.
            // While the clip loads, only the still shows: the GIF file some
            // providers (Tenor, Giphy) also give as the thumbnail is megabytes
            // to fetch and decode, for a picture the clip replaces a moment
            // later. It plays only if the clip can't.
            let video = e.video_url();
            let url = match video.as_deref() {
                Some(v) if !crate::video::failed(v) => crate::video::current_frame(ui.ctx(), v, super::animating()).unwrap_or_else(|| still.clone()),
                _ => super::animated_or_still(ui, e.gif_url().as_deref(), &still, vec2(w, h)),
            };
            let r = ui.add(egui::Image::new(url).fit_to_exact_size(vec2(w, h)).rounding(8.0).sense(Sense::click()));
            super::note_media(ui, &r, &e.gif_url().unwrap_or_else(|| still.clone()), e.url.as_deref().unwrap_or(&media.url));
            let (rect, id) = (r.rect, r.id);
            if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                let image = e.gif_url().unwrap_or_else(|| still.clone());
                let link = e.url.clone().unwrap_or_else(|| media.url.clone());
                actions.push(UiAction::View(crate::features::MediaView { image, video, link, size: Some((dw, dh)), file: None }));
            }
            self.gif_star(ui, rect, id, || StarGif::of_gifv(e, parts.image), actions);
            return;
        }
        if parts.video.is_some() {
            self.embed_video(ui, m, idx, e, parts, max_w, max_h, 8.0, actions);
        } else if let Some(img) = parts.image {
            self.embed_image(ui, img, max_w, max_h, 8.0, actions);
        }
    }

    /// One picture, fitted; a click opens the viewer.
    fn embed_image(&self, ui: &mut Ui, img: &EmbedMedia, max_w: f32, max_h: f32, rounding: f32, actions: &mut Vec<UiAction>) {
        let (dw, dh) = dims(img, (400.0, 300.0));
        let (w, h) = fit(dw, dh, max_w.min(ui.available_width()), max_h);
        let url = media_url(img);
        let shown = media_sized(ui, img, w, h);
        let r = super::media_image(ui, super::anim(&shown), vec2(w, h), rounding, img.placeholder.as_deref());
        super::note_media(ui, &r, &url, &img.url);
        let (rect, id) = (r.rect, r.id);
        if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            actions.push(UiAction::View(crate::features::MediaView { image: url, video: None, link: img.url.clone(), size: Some((dw, dh)), file: None }));
        }
        self.gif_star(ui, rect, id, || StarGif::of_picture(img), actions);
    }

    /// An embed's video: RustCord's player when Discord proxies the file,
    /// otherwise the poster with Discord's play pill, which swaps in the
    /// provider's player.
    #[allow(clippy::too_many_arguments)]
    fn embed_video(&self, ui: &mut Ui, m: &Message, idx: usize, e: &Embed, parts: &Parts, max_w: f32, max_h: f32, rounding: f32, actions: &mut Vec<UiAction>) {
        let Some(v) = parts.video else { return };
        let (dw, dh) = dims(v, (1280.0, 720.0));
        let (w, h) = fit(dw, dh, max_w.min(ui.available_width()), max_h);
        // Discord never lets a player get smaller than 150 × 144.
        let size = vec2(w.max(150.0).min(ui.available_width()), h.max(144.0));
        if let Some(file) = v.proxy_url.as_deref().filter(|p| !p.is_empty()) {
            self.video_box(ui, file, parts.poster.as_deref(), size, rounding, actions);
            return;
        }
        let provider = e.provider.as_ref().map(|p| p.name.as_str());
        let key = (m.id, idx);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter().rect_filled(rect, rounding, Color32::BLACK);
        if self.embed_playing(key) {
            self.report_player(ui, key, rect, rounding);
            return;
        }
        if let Some(p) = &parts.poster {
            super::paint_cover(ui, rect, p, Rounding::same(rounding));
        }
        let src = crate::embed_view::player_src(provider, &v.url);
        let (play, open) = play_pill(ui, rect.center(), ui.id().with(("embed_play", m.id.0, idx)), src.is_some(), e.url.is_some());
        if let (true, Some(src)) = (play, src) {
            actions.push(play_provider(key, m.channel_id, src, Color32::BLACK, e.url.as_deref()));
        }
        if let (true, Some(url)) = (open, &e.url) {
            actions.push(UiAction::OpenUrl(url.clone()));
        }
    }

    /// Is the provider's player open (or opening) for this embed?
    fn embed_playing(&self, key: crate::embed_view::Key) -> bool {
        self.embed_view.as_ref().is_some_and(|v| v.playing.is_some_and(|(k, _)| k == key)) ||self.embed_request.as_ref().is_some_and(|r| r.key == key)
    }

    /// Tell the app where this frame's player box is (it moves the webview
    /// there after the frame), and whether anything is drawn over it.
    fn report_player(&self, ui: &Ui, key: crate::embed_view::Key, rect: Rect, rounding: f32) {
        let on_top = [rect.center(), rect.left_top() + vec2(2.0, 2.0), rect.right_bottom() - vec2(2.0, 2.0)]
            .iter()
            .all(|p| !ui.clip_rect().contains(*p) || ui.ctx().layer_id_at(*p).map_or(true, |l| l == ui.layer_id()));
        let place = crate::app::PlayerPlace { key, rect, clip: ui.clip_rect(), on_top, rounding, pass: ui.ctx().cumulative_pass_nr() };
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("embed_view_place"), place));
    }

    /// A Spotify / Apple Music link: a card the size of the service's player
    /// that becomes the real player when clicked. Spotify's is drawn as its
    /// player looks (`spotify_card`); otherwise it shows the cover, title and
    /// artist. The player is only loaded on that click.
    #[allow(clippy::too_many_arguments)]
    fn music_card(&self, ui: &mut Ui, m: &Message, idx: usize, e: &Embed, parts: &Parts, src: String, size: Vec2, bg: Color32, rounding: f32, actions: &mut Vec<UiAction>) {
        let key = (m.id, idx);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if self.embed_playing(key) {
            // Under the player, its smooth corners in its colours.
            ui.painter().rect_filled(rect, rounding, self.spotify_card_background(&src).unwrap_or(bg));
            self.report_player(ui, key, rect, rounding);
            return;
        }
        ui.painter().rect_filled(rect, rounding, bg);
        if resp.hovered() {
            hint_player(ui.ctx());
        }
        if e.provider.as_ref().is_some_and(|p| p.name == "Spotify") {
            let ppp = ui.ctx().pixels_per_point();
            let cover = |w: f32| parts.thumbnail.or(parts.image).map(|c| media_sized_at(ppp, c, w, w));
            if let Some((link, card_bg)) = self.spotify_player_card(ui, rect, key, e, &cover, &src, actions) {
                match (link, &e.url) {
                    (true, Some(url)) => actions.push(UiAction::OpenUrl(url.clone())),
                    _ if resp.clicked() => actions.push(play_provider(key, m.channel_id, src, card_bg, e.url.as_deref())),
                    _ => {}
                }
                return;
            }
        }
        let compact = size.y <= 100.0;
        let pad = if compact { 8.0 } else { 16.0 };
        let art = if compact { size.y - 16.0 } else { 120.0 };
        let art_rect = Rect::from_min_size(rect.min + vec2(pad, pad), vec2(art, art));
        if let Some(cover) = parts.thumbnail.or(parts.image) {
            super::paint_cover(ui, art_rect, &media_sized(ui, cover, art, art), Rounding::same(if compact { 6.0 } else { 8.0 }));
        } else {
            ui.painter().rect_filled(art_rect, 6.0, crate::style::rgba(255, 255, 255, 20));
        }
        let x = art_rect.right() + 12.0;
        let text = ui.painter_at(Rect::from_min_max(pos2(x, rect.top()), pos2(rect.right() - 56.0, rect.bottom())));
        let mid = if compact { rect.center().y } else { art_rect.top() + 36.0 };
        let provider = e.provider.as_ref().map(|p| p.name.as_str()).unwrap_or("");
        text.text(pos2(x, mid - 22.0), Align2::LEFT_CENTER, provider, FontId::proportional(11.0), crate::style::rgba(255, 255, 255, 150));
        if let Some(title) = &e.title {
            super::paint_text_emoji(ui, &text, pos2(x, mid - 4.0), title, bold_font(14.0), Color32::WHITE);
        }
        if let Some(d) = e.description.as_deref().and_then(|d| d.lines().next()) {
            super::paint_text_emoji(ui, &text, pos2(x, mid + 15.0), d, FontId::proportional(12.0), crate::style::rgba(255, 255, 255, 170));
        }
        if !compact {
            ui.painter().text(pos2(rect.left() + pad, art_rect.bottom() + 24.0), Align2::LEFT_CENTER, crate::i18n::trf("Press play to load the {provider} player", &[("provider", &provider)]), FontId::proportional(13.0), crate::style::rgba(255, 255, 255, 120));
        }
        // The service's round play button.
        let c = pos2(rect.right() - 32.0, if compact { rect.center().y } else { art_rect.center().y });
        ui.painter().circle_filled(c, if resp.hovered() { 17.0 } else { 16.0 }, Color32::WHITE);
        ui.painter().text(c + vec2(1.0, 0.0), Align2::CENTER_CENTER, icon::PLAY, icon_font(14.0), Color32::BLACK);
        // Open in the browser, top right.
        let open = Rect::from_center_size(pos2(rect.right() - 14.0, rect.top() + 14.0), vec2(20.0, 20.0));
        let open_resp = ui.interact(open, ui.id().with(("music_open", m.id.0, idx)), Sense::click());
        ui.painter().text(open.center(), Align2::CENTER_CENTER, EXTERNAL, icon_font(12.0), crate::style::rgba(255, 255, 255, if open_resp.hovered() { 255 } else { 140 }));
        if let (true, Some(url)) = (open_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Open in Browser")).clicked(), &e.url) {
            actions.push(UiAction::OpenUrl(url.clone()));
        } else if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            actions.push(play_provider(key, m.channel_id, src, bg, e.url.as_deref()));
        }
    }

    /// Discord's video player box: poster and a round play button, then the
    /// playing picture with its controls (shown while hovered or paused).
    pub(super) fn video_box(&self, ui: &mut Ui, url: &str, poster: Option<&str>, size: Vec2, rounding: f32, actions: &mut Vec<UiAction>) -> Rect {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().rect_filled(rect, rounding, Color32::BLACK);
        let player = self.video_player.as_ref().filter(|p| p.url == url);
        // Nothing but the black box to show yet?
        let mut bare = true;
        match player.filter(|p| p.picture_size().is_some()) {
            // (Filling the window it covers this box too.)
            Some(p) if p.fullscreen => {}
            Some(p) => {
                p.paint_picture(ui, rect, rounding);
                bare = false;
            }
            None => {
                // (A player with no picture yet is told here that it is in view.)
                if let Some(p) = player {
                    p.paint_picture(ui, rect, rounding);
                }
                if let Some(p) = poster {
                    let image = egui::Image::new(p).rounding(rounding);
                    let poll = image.load_for_size(ui.ctx(), rect.size());
                    bare = !matches!(poll, Ok(egui::load::TexturePoll::Ready { .. }));
                    // (A poster that failed would draw egui's warning sign
                    // over the box: the black box shows instead.)
                    if poll.is_ok() {
                        image.paint_at(ui, rect);
                    }
                }
            }
        }
        self.video_overlay(ui, rect, &resp, url, rounding, bare, actions);
        rect
    }

    /// The player's buttons over `rect` (shared by the chat and full screen),
    /// as Discord's: a round play button in the middle until it plays, and a
    /// 32 px bar of controls at the bottom. `bare`: no picture under them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn video_overlay(&self, ui: &mut Ui, rect: Rect, resp: &Response, url: &str, rounding: f32, bare: bool, actions: &mut Vec<UiAction>) {
        let painter = ui.painter_at(rect);
        let centre_button = |hovered: bool| {
            // Discord's is black at 60 %, which would vanish on a black box.
            let fill = if bare { crate::style::rgba(255, 255, 255, if hovered { 46 } else { 31 }) } else { Color32::from_black_alpha(if hovered { 200 } else { 153 }) };
            painter.circle_filled(rect.center(), 24.0, fill);
            play_triangle(&painter, rect.center(), 24.0, Color32::WHITE);
        };
        let Some(p) = self.video_player.as_ref().filter(|p| p.url == url) else {
            centre_button(resp.hovered());
            if resp.clone().on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(UiAction::VideoToggle(url.to_string()));
            }
            return;
        };
        let st = p.state();
        if let Some(err) = &st.error {
            painter.rect_filled(rect, rounding, Color32::from_black_alpha(170));
            // Wrapped to the box (a portrait video's is narrow), centred together.
            let width = (rect.width() - 24.0).max(40.0);
            let centred = |text: String, size: f32, color: Color32| {
                let mut job = egui::text::LayoutJob::simple(text, FontId::proportional(size), color, width);
                job.halign = egui::Align::Center;
                ui.fonts(|f| f.layout_job(job))
            };
            let message = centred(err.clone(), 13.0, Color32::WHITE);
            let hint = centred(crate::i18n::tr("Click to open it in your browser").to_string(), 12.0, crate::style::rgba(255, 255, 255, 170));
            let top = rect.center().y - (message.size().y + 6.0 + hint.size().y) / 2.0;
            let below = top + message.size().y + 6.0;
            painter.galley(pos2(rect.center().x, top), message, Color32::WHITE);
            painter.galley(pos2(rect.center().x, below), hint, Color32::WHITE);
            if resp.clone().on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(UiAction::OpenUrl(url.to_string()));
            }
            return;
        }
        if st.loading {
            egui::Spinner::new().size(32.0).color(Color32::WHITE).paint_at(ui, Rect::from_center_size(rect.center(), vec2(32.0, 32.0)));
        } else if !st.playing {
            centre_button(false);
        }
        let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 32.0), rect.max);
        // (From this box's own id: the same video can be on screen twice.)
        let id = resp.id.with("video_ctl");
        let seek_id = id.with("seek");
        let seeking = ui.ctx().is_being_dragged(seek_id);
        // A slider being dragged keeps the controls up, even with the pointer off the video.
        let sliding = seeking || ui.ctx().is_being_dragged(id.with("volume"));
        if ui.rect_contains_pointer(rect) || !st.playing || sliding {
            painter.rect_filled(bar, Rounding { sw: rounding, se: rounding, nw: 0.0, ne: 0.0 }, Color32::from_black_alpha(153));
            // 32 px buttons with white 24 px icons: play at the far left,
            // volume and full screen at the far right.
            let button = |ui: &mut Ui, left: f32, key: &str, tip: &str| -> (egui::Pos2, bool) {
                let r = Rect::from_min_size(pos2(left, bar.top()), vec2(32.0, 32.0));
                let b = ui.interact(r, id.with(key), Sense::click());
                (r.center(), b.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr(tip)).clicked())
            };
            let (c, clicked) = button(ui, bar.left(), "play", if st.playing { "Pause" } else { "Play" });
            if st.playing {
                pause_bars(&painter, c, 24.0, Color32::WHITE);
            } else {
                play_triangle(&painter, c, 24.0, Color32::WHITE);
            }
            if clicked {
                actions.push(UiAction::VideoToggle(url.to_string()));
            }
            let (c, clicked) = button(ui, bar.right() - 32.0, "full", if p.fullscreen { "Exit Full Screen" } else { "Full Screen" });
            fullscreen_brackets(&painter, c, 24.0, Color32::WHITE);
            if clicked {
                actions.push(UiAction::VideoFullscreen);
            }
            let (c, clicked) = button(ui, bar.right() - 64.0, "mute", if p.muted { "Unmute" } else { "Mute" });
            let silent = p.muted || p.volume <= 0.0;
            painter.text(c, Align2::CENTER_CENTER, if silent { icon::MUTE } else { icon::SPEAK }, icon_font(18.0), Color32::WHITE);
            if clicked {
                actions.push(UiAction::VideoMute);
            }
            let button = Rect::from_center_size(c, vec2(32.0, 32.0));
            let on = ui.rect_contains_pointer(button);
            if let Some((volume, done)) = media_volume_slider(ui, &painter, id, button, on, if p.muted { 0.0 } else { p.volume }, self.theme.accent, false) {
                actions.push(UiAction::VideoVolume { volume, done });
            }
            // "0:01 / 0:36" after an 8 px gap: 4 px around the text, 2 px
            // around the slash. Left out where the box is too narrow for it.
            let total = st.duration.map(crate::video_player::fmt_time).unwrap_or_else(|| "-:--".into());
            let mut x = bar.left() + 32.0 + 8.0 + 4.0;
            let parts = [crate::video_player::fmt_time(st.position), "/".to_string(), total].map(|s| painter.layout_no_wrap(s, crate::style::medium(12.0), Color32::WHITE));
            let time_w = parts.iter().map(|g| g.size().x).sum::<f32>() + 4.0;
            if x + time_w + 4.0 <= bar.right() - 64.0 {
                for (i, g) in parts.into_iter().enumerate() {
                    let w = g.size().x;
                    painter.galley(pos2(x, bar.center().y - g.size().y / 2.0), g, Color32::WHITE);
                    x += w + if i < 2 { 2.0 } else { 4.0 };
                }
            } else {
                x = bar.left() + 32.0;
            }
            // Seek bar in what is left (7 px either side): a 6 px rail with
            // round ends, blurple up to the position, a knob on hover.
            let rail = Rect::from_min_max(pos2(x + 7.0, bar.center().y - 3.0), pos2(bar.right() - 64.0 - 7.0, bar.center().y + 3.0));
            if rail.width() > 24.0 {
                let sr = ui.interact(rail.expand2(vec2(0.0, 9.0)), seek_id, Sense::click_and_drag());
                let frac = match st.duration {
                    Some(d) if d > 0.0 => (st.position / d).clamp(0.0, 1.0) as f32,
                    _ => 0.0,
                };
                let at = |x: f32| ((x - rail.left()) / rail.width()).clamp(0.0, 1.0);
                let shown = match sr.interact_pointer_pos().filter(|_| sr.dragged()) {
                    Some(pos) => at(pos.x),
                    None => frac,
                };
                painter.rect_filled(rail, 3.0, crate::style::rgba(201, 202, 206, 77));
                let filled = Rect::from_min_max(rail.min, pos2(rail.left() + rail.width() * shown, rail.max.y));
                painter.rect_filled(filled, 3.0, self.theme.accent);
                if sr.hovered() || sr.dragged() {
                    painter.circle_filled(pos2(filled.right(), rail.center().y), 6.0, Color32::WHITE);
                }
                if sr.clicked() || sr.drag_stopped() {
                    if let Some(pos) = sr.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.latest_pos())) {
                        actions.push(UiAction::VideoSeek(url.to_string(), at(pos.x)));
                    }
                }
                sr.on_hover_cursor(CursorIcon::PointingHand);
            }
        }
        // A click on the picture itself plays / pauses.
        if resp.clicked() && resp.interact_pointer_pos().is_some_and(|pos| !bar.contains(pos)) {
            actions.push(UiAction::VideoToggle(url.to_string()));
        }
    }

    /// The playing video filling the window (the player's full-screen
    /// button; Esc leaves).
    pub fn video_fullscreen_ui(&mut self, ctx: &egui::Context) {
        let Some(url) = self.video_player.as_ref().filter(|p| p.fullscreen).map(|p| p.url.clone()) else { return };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if let Some(p) = &mut self.video_player {
                p.fullscreen = false;
            }
            return;
        }
        let screen = ctx.screen_rect();
        let mut actions = Vec::new();
        egui::Area::new(egui::Id::new("video_fullscreen")).order(egui::Order::Tooltip).fixed_pos(screen.min).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
            let player = self.video_player.as_ref();
            if let Some(p) = player {
                p.paint_picture(ui, rect, 0.0);
            }
            self.video_overlay(ui, rect, &resp, &url, 0.0, player.is_none_or(|p| p.picture_size().is_none()), &mut actions);
        });
        for a in actions {
            self.apply_action(a);
        }
    }

    /// One rich embed card.
    #[allow(clippy::too_many_arguments)]
    fn embed_card(&self, ui: &mut Ui, m: &Message, idx: usize, e: &Embed, parts: &Parts, extras: &[(&EmbedMedia, Cover)], hidden: bool, sens: Cover, can_suppress: bool, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        // No colour, or white, is the default grey bar.
        let bar = e.color.filter(|c| *c != 0xffffff).map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)).unwrap_or(overlay(0.2));
        let (max_mw, max_mh) = parts.max_media(e);
        // Media: a video, a gallery, or one picture.
        let gallery = parts.video.is_none() && parts.image.is_some() && !extras.is_empty();
        let has_media = parts.video.is_some() || parts.image.is_some();
        // The 80 px thumbnail shows when there is no media (and next to a
        // rich embed's picture).
        let thumb = parts.thumbnail.filter(|_| !has_media || matches!(parts.kind, "rich" | "audio") && parts.video.is_none());
        // Card width: as wide as its media when that is big enough.
        let mut max_w = GRID_W + 5.0;
        if let Some(o) = parts.image.or(parts.video) {
            let (dw, dh) = dims(o, (400.0, 300.0));
            let (w, _) = fit(dw, dh, max_mw, max_mh);
            if parts.kind == "video" || w >= 300.0 {
                max_w = w.max(if parts.video.is_some() { 150.0 } else { 0.0 }) + 32.0;
            } else if parts.kind == "rich" && gallery {
                max_w = 520.0;
            }
        }
        let width = ui.available_width().min(max_w);
        let mut local = Vec::new();
        // Discord: --background-surface-high, or --background-mod-subtle over a
        // client theme; 4 px corners.
        let outline = Stroke::new(1.0_f32, t.border_subtle);
        let frame = Frame::none()
            .fill(t.card.unwrap_or(if t.layered() { t.bg_hover } else { t.surface_high }))
            .stroke(outline)
            .rounding(4.0)
            // Discord: 2 px of grid padding (+1 border) above the first part's 8 px margin.
            .inner_margin(Margin { left: 16.0, right: 17.0, top: 3.0, bottom: 17.0 })
            .show(ui, |ui| {
                ui.set_max_width(width - 33.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let inner_w = ui.available_width();
                let actions = &mut local;
                // Footer: icon, text • timestamp (12 px medium, wraps).
                let footer = e.footer.as_ref().filter(|f| !f.text.is_empty());
                let footer_icon = footer.and_then(|f| f.proxy_icon_url.clone().or_else(|| f.icon_url.clone())).filter(|u| !u.is_empty());
                let mut footer_text = footer.map(|f| f.text.clone()).unwrap_or_default();
                if let Some(ts) = &e.timestamp {
                    let when = footer_time(ts);
                    footer_text = if footer_text.is_empty() { when.to_string() } else { format!("{footer_text} • {when}") };
                }
                let footer_font = crate::style::medium(12.0);
                let footer_w = if footer_text.is_empty() { 0.0 } else { super::text_emoji_width(ui, &footer_text, &footer_font) + if footer_icon.is_some() { 28.0 } else { 0.0 } };
                // Like Discord's, the card is only as wide as what's in it:
                // its widest line of text, its media, its footer.
                let media_w = match parts.video.or(parts.image) {
                    Some(_) if gallery => inner_w,
                    Some(o) => {
                        let (dw, dh) = dims(o, (400.0, 300.0));
                        let w = fit(dw, dh, max_mw.min(inner_w), max_mh).0;
                        if parts.video.is_some() { w.max(150.0) } else { w }
                    }
                    None => 0.0,
                };
                let thumb_w = if thumb.is_some() { 96.0 } else { 0.0 };
                let floor = (media_w.max(footer_w.ceil()).min(inner_w) - thumb_w).max(0.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let col_w = (inner_w - thumb_w).max(120.0);
                    ui.vertical(|ui| {
                        ui.set_max_width(col_w);
                        ui.set_min_width(floor.min(col_w));
                        ui.spacing_mut().item_spacing.y = 0.0;
                        self.markup_wrapped.set(false);
                        self.embed_text(ui, m, e, parts, col_w, actions);
                        // Text that wrapped fills the whole width.
                        if self.markup_wrapped.get() {
                            ui.set_min_width(col_w);
                        }
                    });
                    if let Some(th) = thumb {
                        ui.add_space(16.0);
                        ui.vertical(|ui| {
                            ui.add_space(8.0);
                            let (dw, dh) = dims(th, (80.0, 80.0));
                            let (w, h) = fit(dw, dh, 80.0, 80.0);
                            if sens.hides() {
                                self.covered_box(ui, vec2(w, h), 4.0, &sens, false, actions);
                                return;
                            }
                            let url = media_url(th);
                            let shown = media_sized(ui, th, w, h);
                            let r = super::media_image(ui, super::anim(&shown), vec2(w, h), 4.0, th.placeholder.as_deref());
                            super::note_media(ui, &r, &url, &th.url);
                            let rect = r.rect;
                            if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                actions.push(UiAction::View(crate::features::MediaView { image: url, video: None, link: th.url.clone(), size: Some((dw, dh)), file: None }));
                            }
                            self.sensitive_eye(ui, rect, &sens, actions);
                        });
                    }
                });

                if let Some(v) = parts.video {
                    ui.add_space(16.0);
                    if sens.hides() {
                        let (dw, dh) = dims(v, (1280.0, 720.0));
                        let (w, h) = fit(dw, dh, max_mw.min(inner_w), max_mh);
                        self.covered_box(ui, vec2(w.max(150.0).min(ui.available_width()), h.max(144.0)), 4.0, &sens, true, actions);
                    } else {
                        let r = ui.scope(|ui| self.embed_video(ui, m, idx, e, parts, max_mw.min(inner_w), max_mh, 4.0, actions)).response.rect;
                        self.sensitive_eye(ui, r, &sens.on_video(true), actions);
                    }
                } else if let Some(img) = parts.image {
                    ui.add_space(16.0);
                    if gallery {
                        let (all, covers): (Vec<&EmbedMedia>, Vec<Cover>) = std::iter::once((img, sens)).chain(extras.iter().copied()).take(4).unzip();
                        self.gallery(ui, &all, &covers, inner_w, max_mh, actions);
                    } else if sens.hides() {
                        let (dw, dh) = dims(img, (400.0, 300.0));
                        let (w, h) = fit(dw, dh, max_mw.min(inner_w).min(ui.available_width()), max_mh);
                        self.covered_box(ui, vec2(w, h), 4.0, &sens, true, actions);
                    } else {
                        let r = ui.scope(|ui| self.embed_image(ui, img, max_mw.min(inner_w), max_mh, 4.0, actions)).response.rect;
                        self.sensitive_eye(ui, r, &sens, actions);
                    }
                }

                if !footer_text.is_empty() {
                    ui.add_space(8.0);
                    let (text, font) = (footer_text, footer_font);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if let Some(icon) = footer_icon {
                            ui.add(egui::Image::new(icon).fit_to_exact_size(vec2(20.0, 20.0)).rounding(10.0));
                        }
                        let text_w = super::text_emoji_width(ui, &text, &font);
                        if text_w <= ui.available_width() {
                            // (16 px lines; 20 next to the icon.)
                            let (row, _) = ui.allocate_exact_size(vec2(text_w.ceil(), if ui.min_rect().width() > 1.0 { 20.0 } else { 16.0 }), Sense::hover());
                            super::paint_text_emoji(ui, ui.painter(), pos2(row.left(), row.center().y), &text, font, t.text_normal);
                        } else {
                            ui.add(egui::Label::new(RichText::new(text).font(font).line_height(Some(16.0)).color(t.text_normal)).wrap());
                        }
                    });
                }
            });
        let r = frame.response.rect;
        if hidden {
            // A spoilered embed: covered until clicked (Discord blurs it).
            let cover = ui.interact(r, ui.id().with(("embed_spoiler", m.id.0, idx)), Sense::click());
            let (bg, bg_hover, _) = spoiler_colors(t);
            ui.painter().rect_filled(r, 4.0, if cover.hovered() { bg_hover } else { bg });
            spoiler_tag(ui, r, cover.hovered());
            if cover.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(UiAction::Reveal(m.id, SPOILER_KEY + idx));
            }
            return;
        }
        actions.append(&mut local);
        paint_embed_bar(ui.painter(), r, 4.0, outline.width, bar);
        // Discord's "remove all embeds" ✕, just right of the card while hovered.
        if can_suppress {
            let x = Rect::from_min_size(pos2(r.right(), r.top() - 2.0), vec2(20.0, 26.0));
            if ui.rect_contains_pointer(r.union(x)) && self.context_menu.is_none() {
                let b = ui.interact(x, ui.id().with(("embed_suppress", m.id.0, idx)), Sense::click());
                ui.painter().text(x.center(), Align2::CENTER_CENTER, icon::CLOSE, icon_font(11.0), if b.hovered() { t.interactive_hover } else { t.interactive_normal });
                if b.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Remove all embeds")).clicked() {
                    actions.push(UiAction::SuppressEmbeds { channel: m.channel_id, msg: m.id });
                }
            }
        }
    }

    /// Provider, author, title, description and fields.
    fn embed_text(&self, ui: &mut Ui, m: &Message, e: &Embed, parts: &Parts, w: f32, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        if let Some(p) = e.provider.as_ref().filter(|p| !p.name.is_empty()) {
            ui.add_space(8.0);
            // 12 px; a link is grey until hovered, then underlined.
            let id = ui.id().with(("embed_provider", m.id.0, p.name.len()));
            let hovered = p.url.is_some() && ui.ctx().read_response(id).is_some_and(|r| r.hovered());
            let mut text = RichText::new(&p.name).size(12.0).color(if hovered {
                t.interactive_hover
            } else if p.url.is_some() {
                t.interactive_normal
            } else {
                t.text_normal
            });
            if hovered {
                text = text.underline();
            }
            let r = ui.add(egui::Label::new(text).sense(Sense::hover()));
            if let Some(url) = p.url.as_deref() {
                if super::leaving::link_clicked(&ui.interact(r.rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand), url) {
                    actions.push(UiAction::OpenUrl(url.to_string()));
                }
            }
        }
        if let Some(a) = e.author.as_ref().filter(|a| !a.name.is_empty()) {
            ui.add_space(8.0);
            let icon_url = a.proxy_icon_url.clone().or_else(|| a.icon_url.clone()).filter(|u| !u.is_empty());
            let name_w = super::text_emoji_width(ui, &a.name, &bold_font(14.0)).ceil() + if icon_url.is_some() { 32.0 } else { 0.0 };
            let (row, resp) = ui.allocate_exact_size(vec2(name_w.min(w), if icon_url.is_some() { 24.0 } else { 22.0 }), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let mut x = row.left();
            if let Some(icon) = icon_url {
                egui::Image::new(icon).rounding(12.0).paint_at(ui, Rect::from_min_size(row.min, vec2(24.0, 24.0)));
                x += 32.0;
            }
            let p = ui.painter_at(row);
            let color = t.header_primary;
            let r = super::paint_text_emoji(ui, &p, pos2(x, row.center().y), &a.name, bold_font(14.0), color);
            if let Some(url) = a.url.as_deref() {
                let over = resp.hover_pos().is_some_and(|pos| pos.x >= x && pos.x <= r.right());
                if over {
                    ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.0_f32, color));
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    if super::leaving::link_clicked(&resp, url) {
                        actions.push(UiAction::OpenUrl(url.to_string()));
                    }
                }
            }
        }
        if let Some(title) = e.title.as_ref().filter(|s| !s.is_empty()) {
            ui.add_space(8.0);
            let linked = e.url.is_some();
            let color = if linked { t.text_link } else { t.header_primary };
            // (Discord's embed titles and field names are semibold, not bold.)
            self.markup_semibold.set(true);
            let r = ui.scope(|ui| self.render_markdown_with(ui, m, &format!("**{}**", title.replace("**", "")), 16.0, color, linked, actions)).response;
            self.markup_semibold.set(false);
            if let Some(url) = e.url.as_deref() {
                let click = ui.interact(r.rect, ui.id().with(("embed_title", m.id.0, title.len())), Sense::click());
                if click.hovered() {
                    // Underlined while hovered, like Discord's links.
                    ui.painter().hline(r.rect.x_range(), r.rect.bottom() - 1.0, Stroke::new(1.0_f32, color));
                }
                if super::leaving::link_clicked(&click.on_hover_cursor(CursorIcon::PointingHand), url) {
                    actions.push(UiAction::OpenUrl(url.to_string()));
                }
            }
        }
        // Image, video and GIF embeds have no description.
        if let Some(d) = e.description.as_ref().filter(|s| !s.is_empty() && !matches!(parts.kind, "image" | "video" | "gifv")) {
            ui.add_space(8.0);
            self.render_markdown_with(ui, m, d, 14.0, t.text_normal, false, actions);
        }
        // Fields: up to three inline ones share a row, on a 12-column grid
        // with 8 px gaps (so two are halves, three are thirds).
        let mut rows: Vec<&[discord::model::EmbedField]> = Vec::new();
        let mut i = 0;
        while i < e.fields.len() {
            let mut n = 1;
            if e.fields[i].inline {
                while n < 3 && i + n < e.fields.len() && e.fields[i + n].inline {
                    n += 1;
                }
            }
            rows.push(&e.fields[i..i + n]);
            i += n;
        }
        // Discord lays fields on a 12-column grid that is as wide as the
        // card's content: columns sized by the widest field of a shared row,
        // or wider when the text above (or a wrapped line) is.
        let field_w = |f: &discord::model::EmbedField| {
            self.markup_semibold.set(true);
            let name = self.markdown_width(ui, m, &f.name, 14.0, true);
            self.markup_semibold.set(false);
            name.max(self.markdown_width(ui, m, &f.value, 14.0, false)).ceil() + 1.0
        };
        let mut grid_w = if self.markup_wrapped.get() { w } else { ui.min_rect().width() };
        for row in rows.iter().filter(|r| r.len() > 1) {
            let n = row.len() as f32;
            let widest = row.iter().map(|f| field_w(f)).fold(0.0, f32::max);
            grid_w = grid_w.max(widest * n + 8.0 * (n - 1.0));
        }
        let grid_w = grid_w.min(w);
        for row in rows {
            ui.add_space(8.0);
            if row.len() == 1 {
                self.embed_field(ui, m, &row[0], actions);
                continue;
            }
            let col = (grid_w - 8.0 * (row.len() as f32 - 1.0)) / row.len() as f32;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for f in row {
                    ui.vertical(|ui| {
                        ui.set_width(col);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        self.embed_field(ui, m, f, actions);
                    });
                }
            });
        }
    }

    fn embed_field(&self, ui: &mut Ui, m: &Message, f: &discord::model::EmbedField, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        if !f.name.trim().is_empty() {
            self.markup_semibold.set(true);
            self.render_markdown_with(ui, m, &format!("**{}**", f.name.replace("**", "")), 14.0, t.header_primary, false, actions);
            self.markup_semibold.set(false);
            ui.add_space(2.0);
        }
        if !f.value.trim().is_empty() {
            self.render_markdown_with(ui, m, &f.value, 14.0, t.text_normal, false, actions);
        }
    }

    /// Discord's embed gallery (2–4 pictures): two columns 4 px apart inside
    /// one rounded box `max_h` tall; with three, the first fills the left
    /// column; each is cropped to fill its cell and opens the viewer.
    fn gallery(&self, ui: &mut Ui, images: &[&EmbedMedia], covers: &[Cover], w: f32, max_h: f32, actions: &mut Vec<UiAction>) {
        let gap = 4.0;
        let (rect, _) = ui.allocate_exact_size(vec2(w, max_h), Sense::hover());
        let col_w = (w - gap) / 2.0;
        let half_h = (max_h - gap) / 2.0;
        let (left, right) = (rect.left(), rect.left() + col_w + gap);
        let cell = |x: f32, row: usize, rows: usize| {
            let (y, h) = if rows == 1 { (rect.top(), max_h) } else { (rect.top() + row as f32 * (half_h + gap), half_h) };
            Rect::from_min_size(pos2(x, y), vec2(col_w, h))
        };
        // Discord's order: 1 top-left, 2 top-right, 3 bottom-left (or
        // bottom-right when there are three), 4 bottom-right.
        let cells: Vec<Rect> = match images.len() {
            2 => vec![cell(left, 0, 1), cell(right, 0, 1)],
            3 => vec![cell(left, 0, 1), cell(right, 0, 2), cell(right, 1, 2)],
            _ => vec![cell(left, 0, 2), cell(right, 0, 2), cell(left, 1, 2), cell(right, 1, 2)],
        };
        for (i, (img, r)) in images.iter().zip(cells).enumerate() {
            let near = |a: f32, b: f32| (a - b).abs() < 0.5;
            let c = |on: bool| if on { 4.0 } else { 0.0 };
            let rounding = Rounding {
                nw: c(near(r.left(), rect.left()) && near(r.top(), rect.top())),
                ne: c(near(r.right(), rect.right()) && near(r.top(), rect.top())),
                sw: c(near(r.left(), rect.left()) && near(r.bottom(), rect.bottom())),
                se: c(near(r.right(), rect.right()) && near(r.bottom(), rect.bottom())),
            };
            let sens = covers.get(i).copied().unwrap_or(Cover::CLEAR).in_cell(i);
            if sens.hides() {
                self.paint_sensitive(ui, r, rounding, &sens, false, actions);
                continue;
            }
            let url = media_url(img);
            let (nw, nh) = dims(img, (400.0, 300.0));
            let cover = (r.width() / nw.max(1.0)).max(r.height() / nh.max(1.0));
            let shown = media_sized(ui, img, nw * cover, nh * cover);
            super::paint_cover(ui, r, &super::anim(&shown), rounding);
            let resp = ui.interact(r, ui.id().with(("gallery", i, &img.url)), Sense::click());
            super::note_media(ui, &resp, &url, &img.url);
            let id = resp.id;
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                actions.push(UiAction::View(crate::features::MediaView { image: url, video: None, link: img.url.clone(), size: Some(dims(img, (400.0, 300.0))), file: None }));
            }
            self.gif_star(ui, r, id, || StarGif::of_picture(img), actions);
            self.sensitive_eye(ui, r, &sens, actions);
        }
    }

    // ---- components -------------------------------------------------------------

    pub(super) fn components_ui(&self, ui: &mut Ui, m: &Message, comps: &[Component], actions: &mut Vec<UiAction>) {
        if !comps.is_empty() {
            // Discord: 4 px under the embeds, 6 px between rows (the column
            // adds its own 3 px to each).
            ui.add_space(1.0);
            for (i, c) in comps.iter().enumerate() {
                if i > 0 && matches!(c.kind, 1 | 3 | 5 | 6 | 7 | 8) {
                    ui.add_space(3.0);
                }
                self.component_ui(ui, m, c, actions);
            }
        }
        self.message_notes(ui, m, actions);
    }

    /// Under a message's embeds and buttons: "(edited)" when there is no
    /// text for it to follow, a failed interaction, and Discord's "Only you
    /// can see this" line with its dismiss link.
    fn message_notes(&self, ui: &mut Ui, m: &Message, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        if m.content.is_empty() && m.edited_timestamp.is_some() && m.meta.edit_history.is_empty() && !m.meta.deleted {
            ui.label(RichText::new(crate::i18n::tr("(edited)")).size(10.0).color(t.text_muted));
        }
        if self.interaction_failed == Some(m.id) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 7.0, t.danger);
                ui.painter().text(r.center(), Align2::CENTER_CENTER, "!", bold_font(11.0), Color32::WHITE);
                ui.label(RichText::new(crate::i18n::tr("This interaction failed")).size(12.0).color(t.danger));
            });
        }
        if m.flags & (1 << 6) != 0 {
            ui.add_space(1.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                // Discord's eye.
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 16.0), Sense::hover());
                let c = pos2(r.left() + 8.0, r.center().y);
                let col = t.text_muted;
                let eye: Vec<egui::Pos2> = (0..=16)
                    .map(|k| {
                        let a = std::f32::consts::TAU * k as f32 / 16.0;
                        pos2(c.x + 7.0 * a.cos(), c.y + 4.5 * a.sin())
                    })
                    .collect();
                ui.painter().add(egui::Shape::closed_line(eye, Stroke::new(1.3_f32, col)));
                ui.painter().circle_filled(c, 2.2, col);
                ui.label(RichText::new(crate::i18n::tr("Only you can see this • ")).size(12.0).color(t.text_muted));
                let id = ui.id().with(("dismiss", m.id.0));
                let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
                let mut text = RichText::new(crate::i18n::tr("Dismiss message")).size(12.0).color(t.text_link);
                if hovered {
                    text = text.underline();
                }
                let r = ui.add(egui::Label::new(text).sense(Sense::hover()));
                if ui.interact(r.rect, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    actions.push(UiAction::Dismiss { channel: m.channel_id, msg: m.id });
                }
            });
        }
    }

    fn component_ui(&self, ui: &mut Ui, m: &Message, c: &Component, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        match c.kind {
            // Action row.
            1 => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for child in &c.components {
                        self.component_ui(ui, m, child, actions);
                    }
                });
            }
            2 => {
                if let Some(a) = component_button(ui, t, m, c, self.interaction_state(m.id, c.custom_id.as_deref()), self.store.lurking_in(m.channel_id)) {
                    actions.push(a);
                }
            }
            3 | 5 | 6 | 7 | 8 => self.select_menu(ui, m, c, actions),
            // Section: text on the left, a thumbnail / button on the right.
            9 => {
                ui.add_space(4.0);
                let w = ui.available_width().min(560.0);
                ui.horizontal_top(|ui| {
                    let side = match c.accessory.as_deref().map(|a| a.kind) {
                        Some(11) => 85.0 + 16.0,
                        Some(2) => 140.0,
                        _ => 0.0,
                    };
                    ui.vertical(|ui| {
                        ui.set_width((w - side).max(120.0));
                        for child in &c.components {
                            self.component_ui(ui, m, child, actions);
                        }
                    });
                    if let Some(acc) = c.accessory.as_deref() {
                        ui.add_space(16.0);
                        ui.vertical(|ui| self.component_ui(ui, m, acc, actions));
                    }
                });
            }
            10 => {
                if let Some(text) = c.content.as_deref() {
                    self.render_markdown_with(ui, m, text, 16.0, t.text_normal, false, actions);
                }
            }
            11 => {
                if let Some(media) = &c.media {
                    let sens = self.component_cover(m, media, self.sensitive_mask(m));
                    if sens.hides() {
                        self.covered_box(ui, vec2(85.0, 85.0), 8.0, &sens, false, actions);
                        return;
                    }
                    let url = media.best_url();
                    let r = ui.add(egui::Image::new(super::anim(&url)).fit_to_exact_size(vec2(85.0, 85.0)).rounding(8.0).sense(Sense::click()));
                    super::note_media(ui, &r, &url, &media.url);
                    let rect = r.rect;
                    if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        let size = media.width.zip(media.height).map(|(w, h)| (w as f32, h as f32));
                        actions.push(UiAction::View(crate::features::MediaView { image: url, video: None, link: media.url.clone(), size, file: None }));
                    }
                    self.sensitive_eye(ui, rect, &sens, actions);
                }
            }
            12 => {
                ui.add_space(4.0);
                let w = ui.available_width().min(520.0);
                let items: Vec<EmbedMedia> = c
                    .items
                    .iter()
                    .map(|i| EmbedMedia { url: i.media.url.clone(), proxy_url: i.media.proxy_url.clone(), width: i.media.width, height: i.media.height, placeholder: None, flags: 0 })
                    .collect();
                let mask = self.sensitive_mask(m);
                let covers: Vec<Cover> = c.items.iter().map(|i| self.component_cover(m, &i.media, mask)).collect();
                if items.len() == 1 {
                    let img = &items[0];
                    let (iw, ih) = fit(img.width.unwrap_or(520) as f32, img.height.unwrap_or(300) as f32, w, 350.0);
                    if covers[0].hides() {
                        self.covered_box(ui, vec2(iw, ih), 8.0, &covers[0], true, actions);
                        return;
                    }
                    let url = media_url(img);
                    let shown = media_sized(ui, img, iw, ih);
                    let r = super::media_image(ui, super::anim(&shown), vec2(iw, ih), 8.0, img.placeholder.as_deref());
                    super::note_media(ui, &r, &url, &img.url);
                    let rect = r.rect;
                    if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                        let size = img.width.zip(img.height).map(|(w, h)| (w as f32, h as f32));
                        actions.push(UiAction::View(crate::features::MediaView { image: url, video: None, link: img.url.clone(), size, file: None }));
                    }
                    self.sensitive_eye(ui, rect, &covers[0], actions);
                } else {
                    let refs: Vec<&EmbedMedia> = items.iter().collect();
                    self.gallery(ui, &refs[..refs.len().min(4)], &covers, w, (w * 0.6).round(), actions);
                }
            }
            13 => {
                if let Some(f) = &c.file {
                    let name = f.url.rsplit('/').next().unwrap_or("file").to_string();
                    Frame::none().fill(t.surface_high).stroke(Stroke::new(1.0_f32, t.border_subtle)).rounding(8.0).inner_margin(Margin::same(12.0)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(crate::style::icon::FILE).font(crate::style::icon_font(22.0)).color(t.interactive_normal));
                            ui.label(RichText::new(name).size(15.0).color(t.text_link));
                        });
                    });
                }
            }
            // Separator: a gap, optionally with a line.
            14 => {
                let gap = if c.spacing == Some(2) { 16.0 } else { 8.0 };
                ui.add_space(gap);
                if c.divider.unwrap_or(true) {
                    let w = ui.available_width().min(560.0);
                    let y = ui.cursor().top();
                    ui.painter().hline(ui.cursor().left()..=ui.cursor().left() + w, y, Stroke::new(1.0_f32, t.border_subtle));
                }
                ui.add_space(gap);
            }
            // Container: a card with an optional accent bar, like an embed.
            17 => {
                ui.add_space(4.0);
                let w = ui.available_width().min(600.0);
                let outline = Stroke::new(1.0_f32, t.border_subtle);
                let frame = Frame::none()
                    .fill(t.surface_high)
                    .stroke(outline)
                    .rounding(8.0)
                    .inner_margin(Margin { left: if c.accent_color.is_some() { 20.0 } else { 16.0 }, right: 16.0, top: 16.0, bottom: 16.0 })
                    .show(ui, |ui| {
                        ui.set_width(w - 36.0);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for child in &c.components {
                            self.component_ui(ui, m, child, actions);
                        }
                    });
                if let Some(col) = c.accent_color {
                    let r = frame.response.rect;
                    let bar = Color32::from_rgb((col >> 16) as u8, (col >> 8) as u8, col as u8);
                    paint_embed_bar(ui.painter(), r, 8.0, outline.width, bar);
                }
            }
            _ => {}
        }
    }

    /// A select menu like Discord's: a 400 × 40 box with the placeholder (or
    /// the default pick) and a chevron; clicking drops the option list
    /// (above when there is no room below); choosing one sends it to the app.
    fn select_menu(&self, ui: &mut Ui, m: &Message, c: &Component, actions: &mut Vec<UiAction>) {
        let t = &self.theme;
        let w = ui.available_width().min(400.0);
        let custom_id = c.custom_id.clone().unwrap_or_default();
        let waiting = self.interaction_state(m.id, Some(&custom_id));
        let off = control_off(c, waiting.is_some(), self.store.lurking_in(m.channel_id));
        let fade = if off { 0.5 } else { 1.0 };
        let current = c.options.iter().find(|o| o.default);
        let label = current.map(|o| o.label.clone()).or_else(|| c.placeholder.clone()).unwrap_or_else(|| crate::i18n::tr("Make a selection").into());
        let open = !off && self.open_select.as_ref().is_some_and(|(msg, id)| *msg == m.id && *id == custom_id);
        // Discord sends no options for user, role, mentionable and channel
        // menus: the app lists them, searched in the menu's box.
        let listed = c.kind != 3 && c.options.is_empty();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 40.0), if off { Sense::hover() } else { Sense::click() });
        let border = if open { t.accent } else { overlay(0.2) };
        ui.painter().rect(rect, 8.0, Color32::from_black_alpha(31).gamma_multiply(fade), Stroke::new(1.0_f32, border.gamma_multiply(fade)));
        let choices = (open && listed).then(|| self.listed_menu(ui, m, c, rect, &label));
        if waiting == Some(true) {
            super::interactions::loading_dots(ui, rect.center(), t.text_normal);
        } else if choices.is_none() {
            let mut x = rect.left() + 12.0;
            if let Some(url) = current.and_then(|o| o.emoji.as_ref()).and_then(emoji_url) {
                egui::Image::new(url).tint(Color32::WHITE.gamma_multiply(fade)).paint_at(ui, Rect::from_center_size(pos2(x + 11.0, rect.center().y), vec2(22.0, 22.0)));
                x += 30.0;
            }
            let fg = if current.is_some() { t.text_normal } else { t.text_muted };
            let p = ui.painter_at(Rect::from_min_max(pos2(x, rect.top()), pos2(rect.right() - 34.0, rect.bottom())));
            super::paint_text_emoji(ui, &p, pos2(x, rect.center().y), &label, crate::style::medium(16.0), fg.gamma_multiply(fade));
        }
        // Discord's chevron (18 px box; up while open).
        let cc = pos2(rect.right() - 17.0, rect.center().y);
        let dy = if open { -3.0 } else { 3.0 };
        let chevron = vec![pos2(cc.x - 5.0, cc.y - dy), pos2(cc.x, cc.y + dy), pos2(cc.x + 5.0, cc.y - dy)];
        ui.painter().add(egui::Shape::line(chevron, Stroke::new(1.8_f32, t.interactive_normal.gamma_multiply(fade))));
        let resp = resp.on_hover_cursor(if off { CursorIcon::NotAllowed } else { CursorIcon::PointingHand });
        if resp.clicked() {
            actions.push(UiAction::ToggleSelect { msg: m.id, custom_id: custom_id.clone() });
        }
        if !open {
            return;
        }
        let options: &[SelectOption] = choices.as_deref().map_or(&c.options, |v| v.as_slice());
        // The list: 8 px from the box, at most 282 px tall.
        let row_h = |o: &SelectOption| if o.description.is_some() { 56.0 } else { 40.0 };
        let list_h = (options.iter().map(row_h).sum::<f32>().max(40.0) + 2.0).min(282.0);
        let below = rect.bottom() + 8.0 + list_h <= ui.ctx().screen_rect().bottom() - 8.0;
        let pos = if below { pos2(rect.left(), rect.bottom() + 8.0) } else { pos2(rect.left(), rect.top() - 8.0 - list_h) };
        let area = egui::Area::new(egui::Id::new(("select_list", m.id.0, &custom_id))).order(egui::Order::Foreground).fixed_pos(pos).show(ui.ctx(), |ui| {
            Frame::none()
                .fill(t.bg_floating)
                .stroke(Stroke::new(1.0_f32, t.border_subtle))
                .rounding(8.0)
                .shadow(egui::epaint::Shadow { offset: vec2(0.0, 12.0), blur: 24.0, spread: 0.0, color: Color32::from_black_alpha(61) })
                .show(ui, |ui| {
                    ui.set_width(w - 2.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    crate::ui::scroll::vertical().max_height(list_h - 2.0).show(ui, |ui| {
                        ui.set_width(w - 2.0);
                        if options.is_empty() {
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
                            ui.painter().text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, crate::i18n::tr("No results found."), FontId::proportional(14.0), t.text_muted);
                        }
                        for o in options {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h(o)), Sense::click());
                            if resp.hovered() || o.default {
                                ui.painter().rect_filled(r, 0.0, t.bg_hover);
                            }
                            let mut x = r.left() + 8.0;
                            if let Some(url) = o.emoji.as_ref().and_then(emoji_url) {
                                egui::Image::new(url).paint_at(ui, Rect::from_center_size(pos2(x + 11.0, r.center().y), vec2(22.0, 22.0)));
                                x += 30.0;
                            }
                            let p = ui.painter_at(Rect::from_min_max(pos2(x, r.top()), pos2(r.right() - if o.default { 36.0 } else { 8.0 }, r.bottom())));
                            let ty = if o.description.is_some() { r.top() + 17.0 } else { r.center().y };
                            super::paint_text_emoji(ui, &p, pos2(x, ty), &o.label, bold_font(14.0), t.header_primary);
                            if let Some(d) = &o.description {
                                super::paint_text_emoji(ui, &p, pos2(x, r.top() + 39.0), d, FontId::proportional(14.0), t.text_muted);
                            }
                            if o.default {
                                let cc = pos2(r.right() - 20.0, r.center().y);
                                ui.painter().circle_filled(cc, 10.0, t.accent);
                                ui.painter().text(cc, Align2::CENTER_CENTER, icon::CHECK, icon_font(10.0), Color32::WHITE);
                            }
                            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                actions.push(UiAction::Interact { channel: m.channel_id, msg: m.id, component_type: c.kind, custom_id: custom_id.clone(), values: Some(vec![o.value.clone()]) });
                            }
                        }
                    });
                });
        });
        // A click anywhere else (not on the box, which toggles) or Esc closes it.
        let outside = area.response.clicked_elsewhere() && !resp.clicked() && !ui.rect_contains_pointer(rect);
        if outside || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            actions.push(UiAction::ToggleSelect { msg: m.id, custom_id });
        }
    }

    /// An open user, role, mentionable or channel menu: a search in its box
    /// (focused as it opens) and what it lists, built when it opens and again
    /// only when the search, or the members and channels RustCord knows,
    /// change. Members RustCord hasn't met are asked of Discord by name once
    /// typing pauses, as Discord's client does.
    fn listed_menu(&self, ui: &mut Ui, m: &Message, c: &Component, rect: Rect, hint: &str) -> Arc<Vec<SelectOption>> {
        let t = &self.theme;
        let id = egui::Id::new("listed_menu");
        let menu = (m.id, c.custom_id.clone().unwrap_or_default());
        let pass = ui.ctx().cumulative_pass_nr();
        let now = ui.input(|i| i.time);
        // A menu shown last pass goes on; one opened (again) starts afresh.
        let mut st = ui
            .data(|d| d.get_temp::<ListedMenu>(id))
            .filter(|s| s.menu == menu && s.pass + 1 >= pass)
            .unwrap_or_else(|| ListedMenu { menu, ..Default::default() });
        st.pass = pass;
        let field = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top()), pos2(rect.right() - 34.0, rect.bottom()));
        let mut query = st.query.clone();
        // (In a child, so the row's layout doesn't move: the box is already laid out.)
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let edit = child.add(
            egui::TextEdit::singleline(&mut query)
                .id(egui::Id::new(("listed_menu_search", m.id.0)))
                .frame(false)
                .desired_width(field.width())
                .font(crate::style::medium(16.0))
                .text_color(t.text_normal)
                .hint_text(RichText::new(hint).color(t.text_muted)),
        );
        if !st.focused {
            edit.request_focus();
            st.focused = true;
        }
        if query != st.query {
            st.query = query;
            st.typed_at = now;
        }
        // Discord asks once per search (lowercased), 200 ms after the last key.
        let guild = self.store.channels.get(&m.channel_id).and_then(|ch| ch.guild_id);
        let asking = st.query.trim().to_lowercase();
        if let Some(g) = guild.filter(|_| matches!(c.kind, 5 | 7) && !asking.is_empty() && st.asked != asking) {
            let wait = st.typed_at + 0.2 - now;
            if wait > 0.0 {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(wait));
            } else {
                st.asked = asking.clone();
                self.ask_members(ui.ctx(), g, asking);
            }
        }
        let known = (self.store.members.len(), self.store.channels.len());
        if !st.built.as_ref().is_some_and(|(q, n)| *q == st.query && *n == known) {
            st.options = Arc::new(self.menu_choices(m.channel_id, c, &st.query));
            st.built = Some((st.query.clone(), known));
        }
        let options = st.options.clone();
        ui.data_mut(|d| d.insert_temp(id, st));
        options
    }

    /// Op 8 for the members of a server whose names start with `query`, at
    /// most once a minute for the same search (as Discord's client).
    fn ask_members(&self, ctx: &egui::Context, guild: Id, query: String) {
        let now = ctx.input(|i| i.time);
        let fresh = ctx.data_mut(|d| {
            let asked = d.get_temp_mut_or_default::<HashMap<(Id, String), f64>>(egui::Id::new("member_searches"));
            asked.retain(|_, at| now - *at < 60.0);
            let key = (guild, query.clone());
            if asked.contains_key(&key) {
                return false;
            }
            asked.insert(key, now);
            true
        });
        if fresh {
            self.backend.send(crate::backend::Command::SearchMembers { guild, query });
        }
    }

    /// What a user (5), role (6), mentionable (7) or channel (8) menu offers
    /// for a search, as Discord's client lists them: 15 at most; members by
    /// their name here (nickname, display name, else username), then roles
    /// (not @everyone, highest first); channels of the kinds the app asked
    /// for that you can see. Closer matches first.
    fn menu_choices(&self, channel: Id, c: &Component, query: &str) -> Vec<SelectOption> {
        use discord::model::channel_kind;
        const LIMIT: usize = 15;
        let Some(ch) = self.store.channels.get(&channel) else { return Vec::new() };
        let needle = query.trim().to_lowercase();
        // The whole name, its start, anywhere in it (None: no match).
        let rank = |names: &[&str]| -> Option<u8> {
            if needle.is_empty() {
                return Some(0);
            }
            names
                .iter()
                .filter_map(|n| {
                    let n = n.to_lowercase();
                    (n == needle).then_some(0).or_else(|| n.starts_with(&needle).then_some(1)).or_else(|| n.contains(&needle).then_some(2))
                })
                .min()
        };
        let choice = |label: String, value: Id| SelectOption { label, value: value.to_string(), ..Default::default() };
        let mut found: Vec<(u8, String, Id)> = Vec::new();
        if c.kind == 8 {
            let fits = |k: u8| if c.channel_types.is_empty() { k != channel_kind::GUILD_CATEGORY } else { c.channel_types.contains(&k) };
            let Some(g) = ch.guild_id else {
                // A DM offers only itself.
                let name = ch.name.clone().unwrap_or_else(|| ch.recipients.iter().map(|u| u.display_name()).collect::<Vec<_>>().join(", "));
                return if fits(ch.kind) && rank(&[&name]).is_some() { vec![choice(name, ch.id)] } else { Vec::new() };
            };
            let mut chans: Vec<(u8, i32, Id, String)> = self
                .store
                .channels
                .values()
                .filter(|x| x.guild_id == Some(g) && fits(x.kind) && self.store.can_view(x))
                .filter_map(|x| {
                    let name = x.name.as_deref().unwrap_or_default();
                    let mark = if channel_kind::is_voice(x.kind) || x.kind == channel_kind::GUILD_CATEGORY { "" } else { "#" };
                    rank(&[name]).map(|r| (r, x.position, x.id, format!("{mark}{name}")))
                })
                .collect();
            chans.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
            return chans.into_iter().take(LIMIT).map(|(_, _, id, label)| choice(label, id)).collect();
        }
        if matches!(c.kind, 5 | 7) {
            match ch.guild_id {
                Some(g) => {
                    for ((mg, u), member) in &self.store.members {
                        if *mg != g {
                            continue;
                        }
                        let user = self.store.users.get(u);
                        let username = user.map_or("", |x| x.username.as_str());
                        let shown = member.nick.as_deref().or(user.map(|x| x.display_name())).unwrap_or_default();
                        if let Some(r) = rank(&[shown, username]).filter(|_| !shown.is_empty()) {
                            let label = member.nick.as_deref().map(String::from).or_else(|| user.map(|x| crate::streamer::name(x).into_owned())).unwrap_or_default();
                            found.push((r, label, *u));
                        }
                    }
                }
                None => {
                    for u in &ch.recipients {
                        if let Some(r) = rank(&[u.display_name(), &u.username]) {
                            found.push((r, crate::streamer::name(u).into_owned(), u.id));
                        }
                    }
                }
            }
            found.sort_by_cached_key(|(r, name, _)| (*r, name.to_lowercase()));
            found.truncate(LIMIT);
        }
        if matches!(c.kind, 6 | 7) {
            if let Some(gs) = ch.guild_id.and_then(|g| self.store.guilds.get(&g)) {
                let mut roles: Vec<(u8, i32, Id, String)> = gs
                    .guild
                    .roles
                    .iter()
                    .filter(|r| Some(r.id) != ch.guild_id)
                    .filter_map(|r| rank(&[&r.name]).map(|k| (k, -r.position, r.id, r.name.clone())))
                    .collect();
                roles.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
                let room = LIMIT - found.len();
                found.extend(roles.into_iter().take(room).map(|(k, _, id, name)| (k, name, id)));
            }
        }
        found.into_iter().map(|(_, label, id)| choice(label, id)).collect()
    }
}

/// An open user, role, mentionable or channel menu (one at a time).
#[derive(Clone, Default)]
struct ListedMenu {
    /// The menu: its message and custom id.
    menu: (Id, String),
    /// The last pass it was shown in.
    pass: u64,
    query: String,
    /// The search box has had its focus.
    focused: bool,
    /// When the search last changed, and the last one asked of Discord.
    typed_at: f64,
    asked: String,
    /// The search and the (members, channels) counts the list was built for.
    built: Option<(String, (usize, usize))>,
    options: Arc<Vec<SelectOption>>,
}

/// Whether a bot's control is off: its own `disabled`, or one that goes
/// through the app (anything but a link button) while another interaction
/// is on its way or in a server you only preview, as Discord's are.
fn control_off(c: &Component, waiting: bool, previewing: bool) -> bool {
    let link = c.kind == 2 && c.style == Some(5);
    c.disabled || ((waiting || previewing) && !link)
}

/// A bot button as Discord draws it: 32 px tall, 12 px at the sides, 14 px
/// medium label, a 19 px emoji 4 px before it, an external-link mark on
/// link buttons, half faded when disabled. `waiting` is the message's
/// interaction in flight: three dots on the button that was clicked
/// (`Some(true)`), the others off until the app answers. `previewing`: in
/// a server you only preview, where only link buttons work.
fn component_button(ui: &mut Ui, t: &crate::style::Theme, m: &Message, c: &Component, waiting: Option<bool>, previewing: bool) -> Option<UiAction> {
    let style = c.style.unwrap_or(2);
    let label = c.label.clone().unwrap_or_default();
    let emoji = c.emoji.as_ref().and_then(emoji_url);
    let link = style == 5;
    let off = control_off(c, waiting.is_some(), previewing);
    let g = ui.painter().layout_no_wrap(label.clone(), crate::style::medium(14.0), Color32::PLACEHOLDER);
    let mut content_w = g.size().x;
    if emoji.is_some() {
        content_w += 19.0 + if label.is_empty() { 0.0 } else { 4.0 };
    }
    if link {
        content_w += 20.0;
    }
    let w = (content_w + 24.0).ceil().max(if label.is_empty() { 44.0 } else { 60.0 });
    let (rect, resp): (Rect, Response) = ui.allocate_exact_size(vec2(w, 32.0), if off { Sense::hover() } else { Sense::click() });
    let hovered = resp.hovered() && !off;
    let (fill, hover_fill, stroke) = match style {
        1 => (t.accent, t.accent_hover(), crate::style::rgba(255, 255, 255, 20)),
        3 => (Color32::from_rgb(0x00, 0x86, 0x3a), Color32::from_rgb(0x01, 0x70, 0x31), crate::style::rgba(255, 255, 255, 20)),
        4 => (Color32::from_rgb(0xd2, 0x2d, 0x39), Color32::from_rgb(0xb4, 0x22, 0x2c), crate::style::rgba(255, 255, 255, 20)),
        _ => (overlay(0.12), overlay(0.2), overlay(0.04)),
    };
    let alpha = if off { 0.5 } else { 1.0 };
    ui.painter().rect(rect, 8.0, if hovered { hover_fill } else { fill }.gamma_multiply(alpha), Stroke::new(1.0_f32, stroke.gamma_multiply(alpha)));
    let fg = if matches!(style, 1 | 3 | 4) { Color32::WHITE } else { Color32::from_rgb(251, 251, 251) }.gamma_multiply(alpha);
    if waiting == Some(true) && !link {
        super::interactions::loading_dots(ui, rect.center(), Color32::WHITE);
        resp.on_hover_cursor(CursorIcon::NotAllowed);
        return None;
    }
    let mut x = rect.center().x - content_w / 2.0;
    if let Some(url) = &emoji {
        let r = Rect::from_center_size(pos2(x + 9.5, rect.center().y), vec2(19.0, 19.0));
        egui::Image::new(url.as_str()).tint(Color32::WHITE.gamma_multiply(alpha)).paint_at(ui, r);
        x += 19.0 + if label.is_empty() { 0.0 } else { 4.0 };
    }
    if !label.is_empty() {
        let gw = g.size().x;
        ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
        x += gw;
    }
    if link {
        ui.painter().text(pos2(x + 12.0, rect.center().y), Align2::CENTER_CENTER, EXTERNAL, crate::style::icon_font(13.0), fg);
    }
    let resp = if link { resp.on_hover_text(c.url.clone().unwrap_or_default()) } else { resp };
    let resp = resp.on_hover_cursor(if off { CursorIcon::NotAllowed } else { CursorIcon::PointingHand });
    if link {
        let url = c.url.clone().filter(|_| !off)?;
        return super::leaving::link_clicked(&resp, &url).then_some(UiAction::OpenUrl(url));
    }
    if !resp.clicked() {
        return None;
    }
    Some(UiAction::Interact {
        channel: m.channel_id,
        msg: m.id,
        component_type: 2,
        custom_id: c.custom_id.clone().unwrap_or_default(),
        values: None,
    })
}


/// Discord's volume slider over a media player's speaker button: while the
/// pointer is on the button (`button_on`) or the slider, and 150 ms after it
/// leaves, a dark pill stands on the button's top with a rail that fills in
/// the theme's accent from the bottom. (Discord: 72 px rail, 4 / 8 px
/// padding, black at 68 %, 8 px corners, a 10 px grabber.) The level picked
/// and whether the pointer let go (to save it), when it's moved.
/// `own_layer`: `ui` is a floating layer of its own, which then takes the
/// slider's size while it shows (or the pointer would never be over it).
pub(super) fn media_volume_slider(ui: &mut Ui, painter: &egui::Painter, id: egui::Id, button: Rect, button_on: bool, volume: f32, accent: Color32, own_layer: bool) -> Option<(f32, bool)> {
    const HIDE_AFTER: f64 = 0.15;
    let pill = Rect::from_min_max(pos2(button.center().x - 7.0, button.top() - 88.0), pos2(button.center().x + 7.0, button.top()));
    let rail = pill.shrink2(vec2(4.0, 8.0));
    let slider_id = id.with("volume");
    let shown_id = id.with("volume_shown");
    let now = ui.input(|i| i.time);
    let dragging = ui.ctx().is_being_dragged(slider_id);
    let pointer_on = button_on || ui.rect_contains_pointer(pill.expand(6.0)) || dragging;
    let last_on: Option<f64> = ui.ctx().data(|d| d.get_temp(shown_id));
    if pointer_on {
        ui.ctx().data_mut(|d| d.insert_temp(shown_id, now));
    } else {
        let at = last_on.filter(|at| now - at < HIDE_AFTER)?;
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(HIDE_AFTER - (now - at)));
    }
    if own_layer {
        ui.allocate_rect(pill, Sense::hover());
    }
    let at = |y: f32| ((rail.bottom() - y) / rail.height()).clamp(0.0, 1.0);
    let r = ui.interact(pill, slider_id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::PointingHand);
    let shown = match r.interact_pointer_pos().filter(|_| r.dragged() || r.clicked()) {
        Some(pos) => at(pos.y),
        None => volume,
    };
    painter.rect_filled(pill, 7.0, Color32::from_black_alpha(173));
    painter.rect_filled(rail, 3.0, crate::style::rgba(201, 202, 206, 77));
    let filled = Rect::from_min_max(pos2(rail.left(), rail.bottom() - rail.height() * shown), rail.max);
    if shown > 0.0 {
        painter.rect_filled(filled, 3.0, accent);
    }
    if r.hovered() || dragging {
        painter.circle_filled(pos2(rail.center().x, filled.top()), 5.0, accent);
    }
    let pos = r.interact_pointer_pos()?;
    (r.dragged() || r.clicked() || r.drag_stopped()).then(|| (at(pos.y), r.clicked() || r.drag_stopped()))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_colour_bar_covers_the_outline_beside_it() {
        let card = Rect::from_min_max(pos2(64.0, 66.0), pos2(400.0, 356.0));
        let (shape, strip) = embed_bar(card, 1.0, true);
        // From the outline's outer edge, 4 px wide, as tall as the outline.
        assert_eq!(strip, Rect::from_min_max(pos2(63.0, 65.0), pos2(67.0, 357.0)));
        assert_eq!(shape, card.expand(1.0));
    }

    #[test]
    fn a_see_through_bar_stays_inside_the_outline() {
        let card = Rect::from_min_max(pos2(64.0, 66.0), pos2(400.0, 356.0));
        let (shape, strip) = embed_bar(card, 1.0, false);
        assert_eq!(shape, card);
        assert_eq!(strip, Rect::from_min_max(pos2(64.0, 66.0), pos2(68.0, 356.0)));
        // The no-colour fallback is see-through.
        assert!(!overlay(0.2).is_opaque());
    }

    /// Discord's component states: in a server you only preview (or while an
    /// interaction is on its way) buttons and select menus are off; link
    /// buttons still open their link.
    #[test]
    fn controls_that_reach_the_app_are_off_in_preview_mode() {
        let c = |v: serde_json::Value| serde_json::from_value::<Component>(v).unwrap();
        let button = c(serde_json::json!({ "type": 2, "style": 1, "custom_id": "a" }));
        let link = c(serde_json::json!({ "type": 2, "style": 5, "url": "https://example.com" }));
        let select = c(serde_json::json!({ "type": 3, "custom_id": "s", "options": [] }));
        for x in [&button, &select] {
            assert!(control_off(x, false, true) && control_off(x, true, false));
            assert!(!control_off(x, false, false));
        }
        assert!(!control_off(&link, true, true));
        let disabled = c(serde_json::json!({ "type": 2, "style": 5, "url": "https://example.com", "disabled": true }));
        assert!(control_off(&disabled, false, false));
    }
}
