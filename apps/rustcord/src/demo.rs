//! `--demo` mode: a simulated Discord, so RustCord and Rencord
//! can be tried without an account. Everything flows through the same
//! gateway-event code paths as the real client.

use crate::backend::{spawn_theme_fetch, Command, Emitter, Event};
use discord::gateway::GatewayEvent;
use discord::model::{Id, Message};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::sleep;

const ME: u64 = 1000;
const FERRIS: u64 = 1001;
const CLIPPY: u64 = 1002;
const CORRO: u64 = 1003;
const BOT: u64 = 1004;
/// Discord's own system account (official notifications).
const SYSTEM: u64 = 1005;
/// Someone Discord suggests you add (Friends → Suggestions).
const SUGGESTED: u64 = 1006;
/// Someone you blocked: their messages fold into one row.
const BLOCKED: u64 = 1007;

const G_RUST: u64 = 10;
const C_RUST_TEXT: u64 = 11;
const C_GENERAL: u64 = 12;
const C_RENCORD: u64 = 13;
const C_LINKS: u64 = 14;
const C_RUST_VOICE_CAT: u64 = 15;
const C_HANGOUT: u64 = 16;
/// Many GIFs at once (clips and files), for playback performance.
const C_GIFS: u64 = 17;
/// Stickers of every kind, for playback and the sticker popout.
const C_STICKERS: u64 = 18;
const C_IDEAS: u64 = 19;

const G_VEN: u64 = 20;
/// Dev aid for applications: a server you applied to and aren't in.
const G_APPLIED: u64 = 30;
const C_VEN_CAT: u64 = 21;
const C_VEN_CHAT: u64 = 22;
const C_THEMES: u64 = 23;
const C_MOD_ONLY: u64 = 24;
/// A voice channel you see but can't join.
const C_STAFF_VOICE: u64 = 25;

const DM_FERRIS: u64 = 30;
const DM_GROUP: u64 = 31;
const DM_CLIPPY: u64 = 32;
const DM_SYSTEM: u64 = 33;
const DM_REQUEST: u64 = 34;

fn iso(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .to_rfc3339()
}

struct IdGen(AtomicU64);

impl IdGen {
    fn next(&self) -> u64 {
        let n = self.0.fetch_add(1, Ordering::Relaxed) & 0xFFF;
        Id::from_timestamp_ms(crate::app::now_ms()).0 | n
    }
}

fn user(id: u64) -> Value {
    // The legacy discriminator only picks which of Discord's default avatars is used.
    let (username, global, bot, disc) = match id {
        ME => ("you", "You", false, "0001"),
        // (avatars stay Discord's defaults in the demo)
        FERRIS => ("ferris", "Ferris", false, "0004"),
        CLIPPY => ("clippy", "Clippy", false, "0003"),
        CORRO => ("corro", "Corro the Unsafe Rusturchin", false, "0005"),
        BOT => ("rencord-bot", "Rencord Bot", true, "0002"),
        SYSTEM => ("discord", "Discord", false, "0000"),
        SUGGESTED => ("gopher", "Gopher", false, "0002"),
        BLOCKED => ("garbage-collector", "Garbage Collector", false, "0001"),
        _ => ("someone", "Someone", false, "0"),
    };
    // Server tags (the chip after the name).
    let tag = match id {
        ME | FERRIS => Some((G_RUST, "RUST")),
        CORRO => Some((G_VEN, "VEN")),
        _ => None,
    };
    let primary_guild = tag.map(|(g, t)| json!({ "identity_guild_id": g.to_string(), "identity_enabled": true, "tag": t, "badge": null }));
    json!({
        "id": id.to_string(), "username": username, "global_name": global, "avatar": null, "bot": bot,
        "discriminator": disc, "primary_guild": primary_guild, "system": id == SYSTEM,
        // A Nitro gradient display name on you.
        "display_name_styles": if id == ME { json!({ "font_id": 11, "effect_id": 2, "colors": [0x5865F2, 0xEB459E] }) } else { Value::Null },
        // Verified app flag on the demo bot.
        "public_flags": if id == BOT { 1 << 16 } else { 0 },
    })
}

fn profile(user_id: u64, guild: Option<u64>) -> Value {
    let (bio, pronouns, accent) = match user_id {
        ME => ("Trying out **RustCord** 🦀", "they/them", 0x5865F2),
        FERRIS => ("Rust's unofficial mascot. I like `cargo`, crabs and *memory safety*.", "it/its", 0xE8590C),
        CLIPPY => ("It looks like you're reading my bio. Would you like help with that? 📎", "he/him", 0xFEE75C),
        CORRO => ("unsafe { be_spiky() }", "they/them", 0xEB459E),
        BOT => ("I answer `ping`.", "", 0x57F287),
        _ => ("", "", 0x5865F2),
    };
    let roles = guild.map(|g| member_roles(user_id, g)).unwrap_or_default();
    json!({
        "user": user(user_id),
        "user_profile": { "bio": bio, "pronouns": pronouns, "accent_color": accent },
        "guild_member": guild.map(|_| json!({ "roles": roles, "joined_at": iso(crate::app::now_ms() - 400 * 86_400_000) })),
        "badges": [],
        "mutual_guilds": [{ "id": G_RUST.to_string() }, { "id": G_VEN.to_string() }],
        // A Nitro subscriber since September 2025 (Nitro Platinum).
        "premium_since": (user_id == ME && demo_nitro().as_deref() == Some("2")).then_some("2025-09-03T18:00:00+00:00"),
    })
}

/// Coloured roles: (Rust Lounge id, Vencord Refugees id, name, colour, position, role icon)
const ROLES: &[(u64, u64, &str, u32, i32, Option<&str>)] = &[
    (17, 25, "Crab", 0xE8590C, 4, Some("🦀")),
    (18, 26, "Paperclip", 0xFEE75C, 3, Some("📎")),
    (19, 27, "Unsafe", 0xEB459E, 2, None),
    (40, 41, "Bots", 0x57F287, 1, None),
];

fn roles_json(guild: u64) -> Value {
    // (View Channels, Send Messages, Connect and Speak.)
    let mut roles = vec![json!({ "id": guild.to_string(), "name": "@everyone", "permissions": "3148800", "position": 0 })];
    for (rust, ven, name, color, pos, emoji) in ROLES {
        let id = if guild == G_RUST { rust } else { ven };
        roles.push(json!({ "id": id.to_string(), "name": name, "color": color, "position": pos, "permissions": "0", "unicode_emoji": emoji }));
    }
    Value::Array(roles)
}

fn member_roles(author: u64, guild: u64) -> Vec<String> {
    let index = match author {
        FERRIS => 0,
        CLIPPY => 1,
        CORRO => 2,
        BOT => 3,
        _ => return Vec::new(),
    };
    let (rust, ven, ..) = ROLES[index];
    vec![if guild == G_RUST { rust } else { ven }.to_string()]
}

/// Starting reactions on some scripted messages.
fn reactions_for(text: &str) -> Value {
    let r = |emoji: &str, count: u32, me: bool| json!({ "count": count, "me": me, "emoji": { "id": null, "name": emoji } });
    if text.starts_with("Welcome to **RustCord**") {
        json!([r("🦀", 5, false), r("👍", 2, true)])
    } else if text.starts_with("Markdown works") {
        json!([r("🔥", 3, false)])
    } else if text.starts_with("crab rave") {
        json!([r("🦀", 2, false), r("🎉", 1, false)])
    } else {
        json!([])
    }
}

fn reaction_event(name: &str, channel: Id, msg: Id, user: u64, emoji: &str) -> (String, Value) {
    (
        name.to_string(),
        json!({
            "user_id": user.to_string(), "channel_id": channel.to_string(), "message_id": msg.to_string(),
            "guild_id": guild_of(channel.0).map(|g| g.to_string()),
            "emoji": { "id": null, "name": emoji },
        }),
    )
}

fn guild_of(channel: u64) -> Option<u64> {
    match channel {
        11..=16 => Some(G_RUST),
        21..=24 => Some(G_VEN),
        _ => None,
    }
}

/// Dev aid for applications: `RUSTCORD_DEV_APPLICATION=SUBMITTED` (or
/// `REJECTED`, `STARTED`) puts an application to a server you aren't in
/// into READY, under Pending Applications.
fn demo_applications() -> Value {
    let Ok(status) = crate::diagnostics::dev_var("RUSTCORD_DEV_APPLICATION") else { return json!([]) };
    json!([{
        "guild_id": G_APPLIED.to_string(), "user_id": ME.to_string(), "join_request_id": "31",
        "application_status": status, "rejection_reason": "Tell us a bit more about yourself.", "last_seen": null,
    }])
}

/// Discord's default soundboard sounds (GET /soundboard-default-sounds).
fn default_sounds() -> Value {
    let sound = |id: u64, name: &str, emoji: &str| json!({ "sound_id": id.to_string(), "name": name, "volume": 1.0, "emoji_id": null, "emoji_name": emoji, "available": true });
    json!([sound(1, "quack", "🦆"), sound(2, "airhorn", "🔊"), sound(3, "cricket", "🦗"), sound(4, "golf clap", "⛳"), sound(5, "sad horn", "🎺"), sound(6, "ba dum tss", "🥁")])
}

/// A server's soundboard (SOUNDBOARD_SOUNDS, the answer to gateway op 31).
/// Rust Lounge has one sound it lost the boosts for, and a demo account
/// without Nitro can't play Vencord Refugees' sounds in Rust Lounge's calls.
fn guild_sounds(guild: u64) -> Value {
    let sound = |id: u64, name: &str, emoji: &str, available: bool| {
        json!({ "sound_id": id.to_string(), "name": name, "volume": 0.8, "emoji_id": null, "emoji_name": emoji, "guild_id": guild.to_string(), "available": available, "user_id": FERRIS.to_string() })
    };
    let sounds = match guild {
        G_RUST => json!([sound(9001, "crab rave", "🦀", true), sound(9002, "it compiles", "✅", true), sound(9003, "borrow checker", "🚫", false)]),
        G_VEN => json!([sound(9011, "plugin ping", "🔔", true), sound(9012, "theme reload", "🎨", true)]),
        _ => json!([]),
    };
    json!({ "guild_id": guild.to_string(), "soundboard_sounds": sounds })
}

/// A demo sound's file: 0.6 s of silence (stereo 44.1 kHz WAV), so every
/// sound decodes and plays without making a noise.
fn silent_sound() -> Vec<u8> {
    let data: u32 = 44_100 * 6 / 10 * 4;
    let mut w = Vec::with_capacity(44 + data as usize);
    for part in [&b"RIFF"[..], &(36 + data).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &2u16.to_le_bytes()] {
        w.extend_from_slice(part);
    }
    for part in [&44_100u32.to_le_bytes()[..], &(44_100u32 * 4).to_le_bytes(), &4u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &data.to_le_bytes()] {
        w.extend_from_slice(part);
    }
    w.resize(44 + data as usize, 0);
    w
}

/// Dev aid for the Nitro pages: `RUSTCORD_DEV_NITRO=2` (a Nitro
/// subscriber) or `ru` (a payment method in Russia, where purchases are paused).
fn demo_nitro() -> Option<String> {
    crate::diagnostics::dev_var("RUSTCORD_DEV_NITRO").ok()
}

/// The Nitro pages' requests: no subscriptions or payment methods (unless
/// `demo_nitro` says otherwise), and the plans of Nitro Basic and Nitro at
/// Discord's US prices (Classic and Boosts have none here).
fn billing_api(path: &str) -> Value {
    let plan = |id: &str, interval: u8, price: u32| json!({ "id": id, "interval": interval, "interval_count": 1, "price": price, "currency": "usd" });
    let dev = demo_nitro();
    if path.starts_with("/users/@me/billing/subscriptions") && dev.as_deref() == Some("2") {
        return json!([{ "id": "1", "type": 1, "status": 1, "items": [{ "id": "1", "plan_id": "511651880837840896", "quantity": 1 }] }]);
    }
    if path == "/users/@me/billing/payment-sources" && dev.as_deref() == Some("ru") {
        return json!([{ "id": "1", "type": 1, "default": true, "country": "RU" }]);
    }
    match path.split('/').nth(4) {
        Some("978380684370378762") => json!([plan("978380692553465866", 1, 299), plan("1024422698568122368", 2, 2999)]),
        Some("521847234246082599") => json!([plan("511651880837840896", 1, 999), plan("511651885459963904", 2, 9999)]),
        _ => json!([]),
    }
}

/// The sticker popout's lookups for #stickers: `/stickers/{id}`, the server
/// card `/stickers/{id}/guild` and `/sticker-packs?locale=…` (shapes as Discord sends
/// them, 2026-11-23; the ids are real stickers, so the pictures load).
fn sticker_api(path: &str) -> Result<Value, String> {
    let pack = |id: &str, name: &str| json!({ "id": id, "name": name, "format_type": 3, "type": 1, "pack_id": "823972583707377686" });
    if path.starts_with("/sticker-packs?") {
        return Ok(json!({ "sticker_packs": [{
            "id": "823972583707377686", "name": "Chaos Cat", "cover_sticker_id": "823974092700254238",
            "description": "Need to express some frustration? Anger? Want revenge? Chaos Cat can help.",
            "stickers": [pack("823973720266899506", "Mischievous"), pack("823973812748025937", "Evil"), pack("823974092700254238", "Laugh"), pack("823974203929526292", "Taunt"), pack("823974530686648440", "Screaming")],
        }] }));
    }
    let here = |id: &str, name: &str, format: u8| json!({ "id": id, "name": name, "format_type": format, "type": 2, "guild_id": G_RUST.to_string(), "available": true });
    match path {
        "/stickers/823974530686648440" => Ok(pack("823974530686648440", "Screaming")),
        "/stickers/1317593362869522502" => Ok(here("1317593362869522502", "TurtleDance", 4)),
        "/stickers/865264423663697941" => Ok(here("865264423663697941", "DogChamp", 1)),
        "/stickers/859902015018237973" => Ok(json!({ "id": "859902015018237973", "name": "CaughtIn4k", "format_type": 2, "type": 2, "guild_id": "321845546534830085", "available": true })),
        "/stickers/859902015018237973/guild" => Ok(json!({
            "id": "321845546534830085", "name": "Emoji.gg", "icon": null, "approximate_presence_count": 12345,
            "approximate_member_count": 98765, "features": ["DISCOVERABLE"],
            "stickers": [
                { "id": "859902015018237973", "name": "CaughtIn4k", "format_type": 2 },
                { "id": "1242614475618652180", "name": "Rock", "format_type": 2 },
                { "id": "1317593362869522502", "name": "TurtleDance", "format_type": 4 },
                { "id": "865264423663697941", "name": "DogChamp", "format_type": 1 },
                { "id": "875544476985212958", "name": "Love", "format_type": 1 },
            ],
        })),
        _ => Err("Unknown Sticker".into()),
    }
}

fn message(id: u64, channel: u64, author: u64, content: &str) -> Value {
    let mut v = scripted_message(id, channel, author, content);
    // Discord's scanner has looked at every picture (the sensitive content
    // filters' fixtures below say otherwise on purpose).
    for key in ["attachments", "embeds"] {
        for item in v[key].as_array_mut().into_iter().flatten() {
            if item.get("content_scan_version").is_none() {
                item["content_scan_version"] = json!(4);
            }
        }
    }
    v
}

fn scripted_message(id: u64, channel: u64, author: u64, content: &str) -> Value {
    // Markers in the scripted text add an image or turn the message into a forward.
    if content.starts_with("[[video]]") {
        // A YouTube link, embedded the way Discord gets it.
        let link = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let mut v = message(id, channel, author, link);
        v["embeds"] = json!([{
            "type": "video", "url": link, "color": 0xFF0000,
            "provider": { "name": "YouTube", "url": "https://www.youtube.com" },
            "author": { "name": "Rick Astley", "url": "https://www.youtube.com/@RickAstleyYT" },
            "title": "Rick Astley - Never Gonna Give You Up (Official Video)",
            "description": "The official video for “Never Gonna Give You Up” by Rick Astley.",
            "thumbnail": { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg", "width": 1280, "height": 720 },
            "video": { "url": "https://www.youtube.com/embed/dQw4w9WgXcQ", "width": 1280, "height": 720 },
        }]);
        return v;
    }
    // Someone joining the server, with the button to wave at them.
    if content == "[[join]]" {
        let mut v = message(id, channel, author, "");
        v["type"] = json!(7);
        return v;
    }
    // A reply to a message with a server's own emoji in it, on two lines.
    if content == "[[emojireply]]" {
        let mut v = message(id, channel, author, "the quoted line shows them as pictures");
        v["type"] = json!(19);
        v["message_reference"] = json!({ "channel_id": channel.to_string(), "message_id": (id - 1).to_string(), "guild_id": G_RUST.to_string() });
        v["referenced_message"] = message(id - 1, channel, FERRIS, "both <:cry:1126160979865120818><a:partyblob:392938283556143104>\nand 🦀 too");
        return v;
    }
    // "[[sticker:id:format:name]]": a sticker message (Discord's own Lottie
    // stickers and server APNG / GIF ones animate).
    if let Some(spec) = content.strip_prefix("[[sticker:").and_then(|r| r.strip_suffix("]]")) {
        let mut parts = spec.splitn(3, ':');
        let (sid, format, name) = (parts.next().unwrap_or("0"), parts.next().unwrap_or("1"), parts.next().unwrap_or(""));
        let mut v = message(id, channel, author, "");
        v["sticker_items"] = json!([{ "id": sid, "name": name, "format_type": format.parse::<u8>().unwrap_or(1) }]);
        return v;
    }
    if let Some(which) = content.strip_prefix("[[embed:").and_then(|r| r.strip_suffix("]]")) {
        // Embeds as Discord's API delivers them, one per kind RustCord draws.
        let cdn = |n: u32| format!("https://cdn.discordapp.com/embed/avatars/{n}.png");
        let (text, embeds): (String, Value) = match which {
            // Everything a bot's rich embed can carry.
            "rich" => (String::new(), json!([{
                "type": "rich", "color": 0x57F287, "url": "https://www.rust-lang.org",
                "author": { "name": "Ferris the Crab", "url": "https://rustacean.net", "icon_url": cdn(0), "proxy_icon_url": cdn(0) },
                "title": "Release notes: **RustCord** embeds",
                "description": "A description with *markdown*, `code`, a [masked link](https://example.com), a mention <@1001> and a channel <#12>.\n> and a quote\n- a list item",
                "fields": [
                    { "name": "Inline one", "value": "first of three", "inline": true },
                    { "name": "Inline two", "value": "`second`", "inline": true },
                    { "name": "Inline three", "value": "third", "inline": true },
                    { "name": "Half", "value": "two share a row", "inline": true },
                    { "name": "Half", "value": "as halves", "inline": true },
                    { "name": "Full width", "value": "A field that isn't inline takes the whole row.", "inline": false },
                ],
                "thumbnail": { "url": cdn(1), "proxy_url": cdn(1), "width": 256, "height": 256 },
                "image": { "url": "https://rustacean.net/assets/rustacean-flat-happy.png", "width": 1200, "height": 800 },
                "footer": { "text": "Footer text", "icon_url": cdn(2), "proxy_icon_url": cdn(2) },
                "timestamp": iso(crate::app::now_ms() - 3_600_000),
            }])),
            // A link preview: site name, title, description, small thumbnail.
            "link" => ("https://www.rust-lang.org/learn".into(), json!([{
                "type": "link", "url": "https://www.rust-lang.org/learn",
                "provider": { "name": "Rust Programming Language", "url": "https://www.rust-lang.org" },
                "title": "Learn Rust",
                "description": "A language empowering everyone to build reliable and efficient software.",
                "thumbnail": { "url": cdn(3), "proxy_url": cdn(3), "width": 256, "height": 256 },
            }])),
            // An article: its thumbnail is the big picture.
            "article" => ("https://github.com/rust-lang/rust".into(), json!([{
                "type": "article", "url": "https://github.com/rust-lang/rust",
                "provider": { "name": "GitHub" },
                "title": "GitHub - rust-lang/rust: Empowering everyone to build reliable and efficient software.",
                "description": "Empowering everyone to build reliable and efficient software. - rust-lang/rust",
                "thumbnail": { "url": "https://opengraph.githubassets.com/1/rust-lang/rust", "width": 1200, "height": 600 },
            }])),
            // Four embeds sharing a URL merge into one gallery (a tweet's photos).
            "gallery" => (String::new(), {
                let img = |n: u32| json!({ "url": cdn(n), "proxy_url": cdn(n), "width": 256, "height": 256 });
                json!([
                    { "type": "rich", "url": "https://twitter.com/rustlang/status/1", "color": 0x1DA1F2,
                      "author": { "name": "Rust Language (@rustlang)", "url": "https://twitter.com/rustlang", "icon_url": cdn(4), "proxy_icon_url": cdn(4) },
                      "description": "Four pictures in one post.", "image": img(0),
                      "footer": { "text": "Twitter", "icon_url": cdn(5), "proxy_icon_url": cdn(5) }, "timestamp": iso(crate::app::now_ms() - 90_000_000) },
                    { "type": "rich", "url": "https://twitter.com/rustlang/status/1", "image": img(1) },
                    { "type": "rich", "url": "https://twitter.com/rustlang/status/1", "image": img(2) },
                    { "type": "rich", "url": "https://twitter.com/rustlang/status/1", "image": img(3) },
                ])
            }),
            // A link inside a spoiler hides its embed too.
            "spoiler" => ("the ending: ||https://www.rust-lang.org/learn||".into(), json!([{
                "type": "link", "url": "https://www.rust-lang.org/learn", "title": "Learn Rust",
                "description": "Hidden until you click it.",
            }])),
            "spotify" => ("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into(), json!([{
                "type": "link", "url": "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
                "provider": { "name": "Spotify", "url": "https://spotify.com/" },
                "title": "Never Gonna Give You Up", "description": "Rick Astley · Whenever You Need Somebody · Song · 1987",
                "thumbnail": { "url": "https://i.scdn.co/image/ab67616d0000b2735755e164993798e0c9ef7d7a", "width": 640, "height": 640 },
            }])),
            "soundcloud" => ("https://soundcloud.com/forss/flickermood".into(), json!([{
                "type": "video", "url": "https://soundcloud.com/forss/flickermood", "color": 0xFF5500,
                "provider": { "name": "SoundCloud", "url": "https://soundcloud.com/" },
                "author": { "name": "Forss", "url": "https://soundcloud.com/forss" },
                "title": "Flickermood", "description": "From the Soulhack album",
                "thumbnail": { "url": "https://i1.sndcdn.com/artworks-000067273316-smsiqx-t500x500.jpg", "width": 500, "height": 500 },
                "video": { "url": "https://w.soundcloud.com/player/?url=https%3A%2F%2Fapi.soundcloud.com%2Ftracks%2F293&auto_play=false&show_artwork=true&visual=true&origin=twitter", "width": 435, "height": 400 },
            }])),
            "vimeo" => ("https://vimeo.com/76979871".into(), json!([{
                "type": "video", "url": "https://vimeo.com/76979871", "color": 0x1AB7EA,
                "provider": { "name": "Vimeo", "url": "https://vimeo.com/" },
                "author": { "name": "Vimeo Staff", "url": "https://vimeo.com/staff" },
                "title": "The New Vimeo Player (You Know, For Videos)",
                "thumbnail": { "url": "https://i.vimeocdn.com/video/452001751-8216e0571c251a09d7a8387550942d89f7f86f6398f8ed886e639b0dd50d3c90-d_1280", "width": 1280, "height": 720 },
                "video": { "url": "https://player.vimeo.com/video/76979871?app_id=122963", "width": 1280, "height": 720 },
            }])),
            // A link straight to a video file: Discord proxies it and plays it itself.
            "mp4" => ("https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4".into(), json!([{
                "type": "video", "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4",
                "video": { "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4",
                           "proxy_url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4", "width": 960, "height": 540 },
                "thumbnail": { "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.jpg", "width": 960, "height": 540 },
            }])),
            _ => (String::new(), json!([])),
        };
        let mut v = message(id, channel, author, &text);
        v["embeds"] = embeds;
        if which == "rich" {
            v["reactions"] = json!([
                { "count": 2, "me": true, "emoji": { "id": null, "name": "👍" } },
                { "count": 7, "me": false, "emoji": { "id": null, "name": "🎉" } },
            ]);
        }
        return v;
    }
    // A link to an old message in #general (well past its newest page): a
    // jump there, as a search hit or a pin would make.
    if content.starts_with("[[oldlink]]") {
        let old = history_chain(C_GENERAL).get(120).and_then(|m| m["id"].as_str().map(str::to_string)).unwrap_or_default();
        return message(id, channel, author, &format!("found the thread from last month https://discord.com/channels/{G_RUST}/{C_GENERAL}/{old}"));
    }
    if content.starts_with("[[listen]]") {
        let mut v = message(id, channel, author, "");
        v["activity"] = json!({ "type": 3, "party_id": format!("spotify:{author}") });
        return v;
    }
    // A game mention ("@game"), as Discord sends one: the game named too.
    if content.starts_with("[[gamemention]]") {
        let mut v = message(id, channel, author, "anyone up for <@$1402418491272986635> later?");
        v["mention_games"] = json!([{ "id": "1402418491272986635", "name": "Minecraft", "icon": "166fbad351ecdd02d11a3b464748f66b" }]);
        return v;
    }
    if let Some(rest) = content.strip_prefix("[[gameinvite") {
        let mut v = message(id, channel, author, "");
        let party = if rest.starts_with(":over") { "last-weeks-party" } else { "crab-party" };
        v["activity"] = json!({ "type": 1, "party_id": party });
        v["application"] = json!({ "id": "1400000000000000001", "name": "Crab Rave Racing", "icon": null });
        return v;
    }
    if content.starts_with("[[atttext]]") {
        let mut v = message(id, channel, author, "the parser, and my notes on it");
        v["attachments"] = json!([
            { "id": "903", "filename": "parser.rs", "size": DEMO_SOURCE.len(),
              "url": "https://cdn.discordapp.com/attachments/1/903/parser.rs", "proxy_url": "", "content_type": "text/plain; charset=utf-8" },
            { "id": "904", "filename": "notes.md", "size": DEMO_NOTES.len(),
              "url": "https://cdn.discordapp.com/attachments/1/904/notes.md", "proxy_url": "", "content_type": "text/markdown; charset=utf-8" },
            { "id": "905", "filename": "SPOILER_ending.md", "size": DEMO_NOTES.len(),
              "url": "https://cdn.discordapp.com/attachments/1/905/SPOILER_ending.md", "proxy_url": "", "content_type": "text/markdown; charset=utf-8" },
            { "id": "906", "filename": "SPOILER_save.zip", "size": 1_482_113,
              "url": "https://cdn.discordapp.com/attachments/1/906/SPOILER_save.zip", "proxy_url": "", "content_type": "application/zip" },
        ]);
        return v;
    }
    if content.starts_with("[[attaudio]]") {
        let mut v = message(id, channel, author, "two sound clips");
        v["attachments"] = json!([
            { "id": "907", "filename": "t-rex-roar.mp3", "size": 54_000,
              "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-audio/t-rex-roar.mp3",
              "proxy_url": "https://interactive-examples.mdn.mozilla.net/media/cc0-audio/t-rex-roar.mp3", "content_type": "audio/mpeg" },
            { "id": "908", "filename": "t-rex-roar-again.mp3", "size": 54_000,
              "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-audio/t-rex-roar.mp3?again",
              "proxy_url": "https://interactive-examples.mdn.mozilla.net/media/cc0-audio/t-rex-roar.mp3?again", "content_type": "audio/mpeg" },
        ]);
        return v;
    }
    if content.starts_with("[[attpics]]") {
        // Three pictures: the mosaic, and the media viewer's strip.
        let mut v = message(id, channel, author, "ferris, three ways");
        let pic = |id: &str, name: &str, alt: Option<&str>| {
            let url = format!("https://rustacean.net/assets/{name}");
            json!({ "id": id, "filename": name, "size": 46286, "url": url, "proxy_url": url, "content_type": "image/png", "width": 1200, "height": 800, "description": alt })
        };
        v["attachments"] = json!([
            pic("909", "rustacean-flat-happy.png", Some("Ferris the crab, smiling")),
            pic("910", "rustacean-flat-noshadow.png", None),
            pic("911", "rustacean-orig-noshadow.png", None),
        ]);
        return v;
    }
    // The sensitive content filters: pictures Discord's scanner flagged (16
    // mature sexual, 64 graphic) and one it hasn't looked at yet.
    if let Some(kind) = content.strip_prefix("[[nsfw:").and_then(|r| r.strip_suffix("]]")) {
        let pic = |id: &str, name: &str, flags: u64, version: Value| {
            let url = format!("https://rustacean.net/assets/{name}");
            json!({ "id": id, "filename": name, "size": 46286, "url": url, "proxy_url": url, "content_type": "image/png", "width": 1200, "height": 800, "flags": flags, "content_scan_version": version })
        };
        let mut v = message(id, channel, author, "");
        match kind {
            "one" => v["attachments"] = json!([pic("912", "rustacean-flat-happy.png", 16, json!(4))]),
            "mosaic" => {
                v["content"] = json!("three more: the filters cover two of them");
                v["attachments"] = json!([
                    pic("913", "rustacean-flat-noshadow.png", 64, json!(4)),
                    pic("914", "rustacean-orig-noshadow.png", 0, Value::Null),
                    pic("915", "rustacean-flat-happy.png", 0, json!(4)),
                ]);
            }
            _ => {
                let img = "https://rustacean.net/assets/rustacean-orig-noshadow.png";
                v["content"] = json!("https://rustacean.net");
                v["embeds"] = json!([{ "type": "image", "url": img, "flags": 16, "content_scan_version": 4,
                    "thumbnail": { "url": img, "proxy_url": img, "width": 1200, "height": 800 } }]);
            }
        }
        return v;
    }
    if content.starts_with("[[attvideo]]") {
        let mut v = message(id, channel, author, "a video attachment, and a spoilered picture");
        v["attachments"] = json!([
            { "id": "901", "filename": "flower.mp4", "size": 1_113_000,
              "url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.mp4",
              "proxy_url": "https://interactive-examples.mdn.mozilla.net/media/cc0-videos/flower.jpg",
              "content_type": "video/mp4", "width": 960, "height": 540 },
            { "id": "902", "filename": "SPOILER_rustacean.png", "size": 46286,
              "url": "https://rustacean.net/assets/rustacean-flat-happy.png",
              "proxy_url": "https://rustacean.net/assets/rustacean-flat-happy.png",
              "content_type": "image/png", "width": 1200, "height": 800 },
        ]);
        return v;
    }
    // Dev aid: `[[clip:<address>|<width>|<height>|<file or gif>]]`, any clip as an
    // attachment or a "gifv" embed, for tests with clips of one's own.
    if let Some(clip) = content.strip_prefix("[[clip:").and_then(|r| r.strip_suffix("]]")) {
        let mut parts = clip.split('|');
        let url = parts.next().unwrap_or_default();
        let mut side = || parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(480);
        let (w, h) = (side(), side());
        let name = url.rsplit('/').next().unwrap_or("clip.mp4");
        let mut v = message(id, channel, author, name);
        if parts.next() == Some("gif") {
            v["content"] = json!(url);
            v["embeds"] = json!([{ "type": "gifv", "url": url, "provider": { "name": "GIPHY" },
                "thumbnail": { "url": format!("{url}.png"), "width": w, "height": h },
                "video": { "url": url, "proxy_url": url, "width": w, "height": h } }]);
        } else {
            // (Several, as `<address>,<address>`; a .png is a picture.)
            let file = |(i, url): (usize, &str)| {
                let kind = if url.ends_with(".png") { "image/png" } else { "video/mp4" };
                json!({ "id": (id + i as u64).to_string(), "filename": url.rsplit('/').next(), "size": 1_000_000, "url": url, "proxy_url": url,
                    "content_type": kind, "width": w, "height": h })
            };
            v["attachments"] = url.split(',').enumerate().map(file).collect();
        }
        return v;
    }
    if content.starts_with("[[token]]") {
        // A bot "token card" like the ones crypto-call servers post: author
        // with icon, code chips and emoji, footer, and a row of buttons.
        let mut v = message(id, channel, author, "");
        let refreshed = crate::app::now_ms() / 1000 - 100_000;
        let desc = format!("🟣 Solana @ 🐋 Orca *(WP)*\n\n**Token Stats:**\n💰 **USD:** `$1.47`\n🧢 **MC:** `$89.55M` ➡ `$210.77M` `[29d ATH]`\n🫗 **LIQ:** `$630.49K` `[0.97× 1H]` · 😐\n📊 **VOL:** `$285.27K` · Age: `[1034d]` 🙂\n📉 **1H:** `$8.98K` · `[-1.0%]` 🅱️ `101` 🆂 `37` 😐\n\n**Extra Stats:**\n👥 **TH:** `50.59%`\n🛡️ **AUDIT:** Mint ❔ · Freeze ✅\n🔗 **LINKS:** [Website](https://example.com) · [X](https://x.com)\n\n🔄 **REFRESHED:** <t:{refreshed}:R>\n\n📌 **TIP:** [**Trade on Example!**](https://example.com)");
        v["embeds"] = json!([{
            "type": "rich", "color": 0x5865F2,
            "author": { "name": "⬅️ TOKEN IMAGE", "icon_url": "https://cdn.discordapp.com/embed/avatars/2.png" },
            "title": "$ORCA [$89.55M / -1.0%]",
            "description": desc,
            "footer": { "text": "©2026 Example Tokens. Not financial advice.", "icon_url": "https://cdn.discordapp.com/embed/avatars/1.png" },
        }]);
        v["components"] = json!([{ "type": 1, "components": [
            { "type": 2, "style": 2, "custom_id": "close", "emoji": { "name": "❌" } },
            { "type": 2, "style": 2, "custom_id": "copy", "label": "Copy CA", "emoji": { "name": "📋" } },
            { "type": 2, "style": 1, "custom_id": "refresh", "label": "Refresh", "emoji": { "name": "🔄" } },
            { "type": 2, "style": 2, "custom_id": "img", "label": "Token Img", "emoji": { "name": "🖼️" } }
        ] }]);
        return v;
    }
    if content.starts_with("[[gifv]]") {
        // A GIF link, as Discord embeds it: a looping MP4 clip ("gifv").
        let link = "https://giphy.com/gifs/xT9IgG50Fb7Mi0prBC";
        let mut v = message(id, channel, author, link);
        v["embeds"] = json!([{
            "type": "gifv", "url": link, "provider": { "name": "GIPHY" },
            "thumbnail": { "url": "https://media.giphy.com/media/xT9IgG50Fb7Mi0prBC/giphy_s.gif", "width": 480, "height": 270 },
            "video": { "url": "https://media.giphy.com/media/xT9IgG50Fb7Mi0prBC/giphy.mp4", "width": 480, "height": 270 },
        }]);
        return v;
    }
    if let Some(gid) = content.strip_prefix("[[gifv:").and_then(|r| r.strip_suffix("]]")) {
        // Any Giphy clip by id (the #gifs channel).
        let link = format!("https://giphy.com/gifs/{gid}");
        let mut v = message(id, channel, author, &link);
        v["embeds"] = json!([{
            "type": "gifv", "url": link, "provider": { "name": "GIPHY" },
            "thumbnail": { "url": format!("https://media.giphy.com/media/{gid}/giphy_s.gif"), "width": 480, "height": 270 },
            "video": { "url": format!("https://media.giphy.com/media/{gid}/giphy.mp4"), "width": 480, "height": 270 },
        }]);
        return v;
    }
    if let Some(gid) = content.strip_prefix("[[gif:").and_then(|r| r.strip_suffix("]]")) {
        // A GIF file, as an attachment.
        let url = format!("https://media.giphy.com/media/{gid}/giphy.gif");
        let mut v = message(id, channel, author, "");
        v["attachments"] = json!([{
            "id": "901", "filename": format!("{gid}.gif"), "size": 1_800_000,
            "url": url, "proxy_url": url, "content_type": "image/gif", "width": 480, "height": 270,
        }]);
        return v;
    }
    if let Some(rest) = content.strip_prefix("[[img]]") {
        let mut v = message(id, channel, author, rest.trim());
        v["attachments"] = json!([{
            "id": "900", "filename": "rustacean-flat-happy.png", "size": 46286,
            "url": "https://rustacean.net/assets/rustacean-flat-happy.png",
            "proxy_url": "https://rustacean.net/assets/rustacean-flat-happy.png",
            "content_type": "image/png", "width": 1200, "height": 800,
        }]);
        return v;
    }
    // "[[thread]]": the message a thread was started from (the thread has its id).
    if let Some(rest) = content.strip_prefix("[[thread]]") {
        let mut v = message(id, channel, author, rest.trim());
        v["flags"] = json!(32);
        v["thread"] = json!({
            "id": id.to_string(), "type": 11, "name": "Plugin ideas", "guild_id": guild_of(channel).map(|g| g.to_string()),
            "parent_id": channel.to_string(), "message_count": 3, "last_message_id": (id + 1).to_string(),
            "thread_metadata": { "archived": true, "archive_timestamp": iso(Id(id).timestamp_ms()), "auto_archive_duration": 1440, "locked": false },
        });
        return v;
    }
    if let Some(rest) = content.strip_prefix("[[fwd]]") {
        let mut v = message(id, channel, author, "");
        v["message_reference"] = json!({ "type": 1, "channel_id": C_GENERAL.to_string(), "guild_id": G_RUST.to_string(), "message_id": "1" });
        v["message_snapshots"] = json!([{ "message": { "content": rest.trim(), "timestamp": iso(crate::app::now_ms() - 3_600_000), "attachments": [] } }]);
        return v;
    }
    let guild = guild_of(channel);
    json!({
        "id": id.to_string(),
        "channel_id": channel.to_string(),
        "guild_id": guild.map(|g| g.to_string()),
        "author": user(author),
        // (Corro is in a timeout: the red clock before the name.)
        "member": guild.map(|g| json!({ "roles": member_roles(author, g),
            "communication_disabled_until": (author == CORRO && g == G_RUST).then(|| iso(crate::app::now_ms() + 3_600_000)) })),
        "content": content,
        "timestamp": iso(Id(id).timestamp_ms()),
        "edited_timestamp": null,
        "attachments": [],
        "embeds": [],
        "mentions": [],
        "reactions": reactions_for(content),
        "type": 0,
    })
}

fn chan(id: u64, kind: u8, name: &str, parent: Option<u64>, position: i32) -> Value {
    // A couple of channels start with unread messages.
    let last = matches!(id, C_RENCORD | C_VEN_CHAT).then(|| Id::from_timestamp_ms(crate::app::now_ms() - 60_000).0.to_string());
    json!({
        "id": id.to_string(), "type": kind, "name": name, "position": position,
        "parent_id": parent.map(|p| p.to_string()), "permission_overwrites": [],
        "last_message_id": last,
        // Slowmode in #themes (10 s): its timer by the typing line.
        "rate_limit_per_user": if id == C_THEMES { 10 } else { 0 },
    })
}

/// The demo's READY, with the onboarding server when it's asked for.
fn ready() -> Value {
    let mut v = demo_ready();
    if onboarding_demo() {
        if let Some(guilds) = v["guilds"].as_array_mut() {
            guilds.push(onboarding_guild());
        }
        if let Some(members) = v["merged_members"].as_array_mut() {
            members.push(json!([{ "user_id": ME.to_string(), "roles": [], "flags": 8, "pending": true, "joined_at": iso(crate::app::now_ms() - 60_000) }]));
        }
    }
    v
}

/// Dev aid (`RUSTCORD_DEV_ONBOARDING=1`): "Crab Club", a Community server
/// just joined whose onboarding (three questions, then its rules) is still
/// to do, answered here as Discord would. `=fail` fails its first fetch,
/// which leaves the "You must complete onboarding" page.
const G_ONBOARD: u64 = 80;

fn onboarding_demo() -> bool {
    crate::diagnostics::dev_var_os("RUSTCORD_DEV_ONBOARDING").is_some()
}

fn onboarding_guild() -> Value {
    let c = |id: u64, kind: u8, name: &str, parent: Option<u64>, position: i32| {
        json!({ "id": id.to_string(), "type": kind, "name": name, "position": position, "parent_id": parent.map(|p| p.to_string()), "permission_overwrites": [] })
    };
    json!({
        "id": G_ONBOARD.to_string(), "name": "Crab Club", "icon": null, "splash": null, "owner_id": FERRIS.to_string(),
        "features": ["COMMUNITY", "GUILD_ONBOARDING", "GUILD_ONBOARDING_HAS_PROMPTS", "GUILD_ONBOARDING_EVER_ENABLED", "MEMBER_VERIFICATION_GATE_ENABLED"],
        "rules_channel_id": "82",
        "roles": [
            { "id": G_ONBOARD.to_string(), "name": "@everyone", "permissions": "3072", "position": 0 },
            { "id": "86", "name": "Rustacean", "color": 15_105_570, "position": 1, "permissions": "0" },
            { "id": "87", "name": "Learner", "color": 3_447_003, "position": 2, "permissions": "0" },
        ],
        "channels": [c(81, 4, "Welcome", None, 0), c(82, 0, "rules", Some(81), 0), c(83, 0, "general", Some(81), 1), c(84, 0, "rust-help", Some(81), 2), c(85, 0, "show-and-tell", Some(81), 3)],
    })
}

/// Crab Club's onboarding questions (the last one isn't asked in onboarding).
fn onboarding_prompts() -> Value {
    let option = |id: u64, title: &str, description: &str, emoji: Option<&str>, roles: &[u64], channels: &[u64]| {
        json!({ "id": id.to_string(), "title": title, "description": description, "emoji": emoji.map(|e| json!({ "id": null, "name": e })),
            "role_ids": roles.iter().map(u64::to_string).collect::<Vec<_>>(), "channel_ids": channels.iter().map(u64::to_string).collect::<Vec<_>>() })
    };
    json!({
        "guild_id": G_ONBOARD.to_string(), "enabled": true, "mode": 0, "default_channel_ids": ["83"], "responses": [],
        "prompts": [
            { "id": "800", "type": 0, "title": "What brings you to Crab Club?", "single_select": false, "required": true, "in_onboarding": true, "options": [
                option(801, "Learning Rust", "Beginner questions are welcome", Some("🦀"), &[87], &[84]),
                option(802, "Building things", "Show what you made", Some("🛠️"), &[86], &[85]),
                option(803, "Crab raves", "", Some("🎉"), &[], &[85]),
                option(804, "Just reading", "Lurking is fine too", Some("📚"), &[], &[]),
            ]},
            { "id": "810", "type": 0, "title": "How long have you used Rust?", "single_select": true, "required": false, "in_onboarding": true, "options": [
                option(811, "Less than a year", "", None, &[], &[]),
                option(812, "One to three years", "", None, &[], &[]),
                option(813, "Longer than that", "", None, &[86], &[]),
            ]},
            { "id": "820", "type": 1, "title": "Which editor do you use?", "single_select": false, "required": false, "in_onboarding": true, "options": [
                option(821, "VS Code", "", None, &[], &[]),
                option(822, "Neovim", "", None, &[], &[]),
                option(823, "Zed", "", None, &[], &[]),
                option(824, "RustRover", "", None, &[], &[]),
            ]},
            { "id": "830", "type": 0, "title": "Want event pings?", "single_select": true, "required": false, "in_onboarding": false, "options": [
                option(831, "Yes please", "", None, &[], &[]),
            ]},
        ],
    })
}

fn demo_ready() -> Value {
    let mut mod_only = chan(C_MOD_ONLY, 0, "mod-only", Some(C_VEN_CAT), 3);
    // @everyone is denied VIEW_CHANNEL here, so RustCord's permission
    // calculation hides it like the official client would.
    mod_only["permission_overwrites"] = json!([{ "id": G_VEN.to_string(), "type": 0, "allow": "0", "deny": "1024" }]);
    let mut staff_voice = chan(C_STAFF_VOICE, 2, "Staff Voice", Some(C_VEN_CAT), 4);
    staff_voice["permission_overwrites"] = json!([{ "id": G_VEN.to_string(), "type": 0, "allow": "0", "deny": "1048576" }]);
    // Dev aid: RUSTCORD_DEV_TIMEOUT=1 times you out in the second server.
    let timed_out = crate::diagnostics::dev_var_os("RUSTCORD_DEV_TIMEOUT").map(|_| iso(crate::app::now_ms() + 7_509_000));
    // A user limit, for Discord's "people / limit" pill on the row.
    let mut hangout = chan(C_HANGOUT, 2, "Hangout", Some(C_RUST_VOICE_CAT), 0);
    hangout["user_limit"] = json!(5);

    // Dev aid: RUSTCORD_DEV_NITRO=2 makes you a Nitro subscriber, in the
    // experiments Discord had a Nitro account in (2026-12-12).
    let mut me = user(ME);
    let mut apex = Vec::new();
    if demo_nitro().as_deref() == Some("2") {
        me["premium_type"] = json!(2);
        let names = [
            "2026-03-croissant",
            "2026-03-l-3pp",
            "2026-03-steelseries-3p-recurring",
            "2026-09-youtube-3p",
            "2026-11-norbs",
            "2026-04-quests-premium-orb-multiplier-marketing",
            "2026-09-nitro-file-upload-rollout",
            "2026-09-hexagon-campaign-client",
        ];
        apex = names.iter().map(|n| json!([crate::store::murmur3(n.as_bytes()), 1, 0, 1, 1, null])).collect();
    }
    json!({
        "v": 9,
        "user": me,
        "session_id": "demo",
        "guild_join_requests": demo_applications(),
        "apex_experiments": { "assignments": { "1": { ME.to_string(): { "assignments": apex } } } },
        "guilds": [
            {
                "id": G_RUST.to_string(), "name": "Rust Lounge", "icon": null, "owner_id": ME.to_string(),
                "roles": roles_json(G_RUST),
                "voice_states": hangout_voice(),
                "channels": [
                    chan(C_RUST_TEXT, 4, "Text Channels", None, 0),
                    chan(C_GENERAL, 0, "general", Some(C_RUST_TEXT), 0),
                    chan(C_RENCORD, 0, "rencord-dev", Some(C_RUST_TEXT), 1),
                    chan(C_LINKS, 0, "🔗・links", Some(C_RUST_TEXT), 2),
                    chan(C_GIFS, 0, "gifs", Some(C_RUST_TEXT), 3),
                    chan(C_STICKERS, 0, "stickers", Some(C_RUST_TEXT), 4),
                    chan(C_IDEAS, 15, "ideas", Some(C_RUST_TEXT), 5),
                    chan(C_RUST_VOICE_CAT, 4, "Voice Channels", None, 1),
                    hangout,
                ],
            },
            {
                "id": G_VEN.to_string(), "name": "Vencord Refugees", "icon": null, "owner_id": FERRIS.to_string(),
                // A Community server (Discord's house badge before its name).
                "features": ["COMMUNITY"],
                "roles": roles_json(G_VEN),
                "channels": [
                    chan(C_VEN_CAT, 4, "Chat", None, 0),
                    chan(C_VEN_CHAT, 0, "chat", Some(C_VEN_CAT), 0),
                    chan(C_THEMES, 0, "themes", Some(C_VEN_CAT), 1),
                    mod_only,
                    staff_voice,
                ],
            },
        ],
        "private_channels": [
            { "id": DM_FERRIS.to_string(), "type": 1, "recipients": [user(FERRIS)], "last_message_id": Id::from_timestamp_ms(crate::app::now_ms() - 60_000).0.to_string() },
            { "id": DM_GROUP.to_string(), "type": 3, "name": "crab rave planning", "recipients": [user(FERRIS), user(CORRO)],
              "last_message_id": Id::from_timestamp_ms(crate::app::now_ms() - 120_000).0.to_string() },
            { "id": DM_CLIPPY.to_string(), "type": 1, "recipients": [user(CLIPPY)], "last_message_id": Id::from_timestamp_ms(crate::app::now_ms() - 600_000).0.to_string() },
            { "id": DM_SYSTEM.to_string(), "type": 1, "recipients": [user(SYSTEM)], "last_message_id": Id::from_timestamp_ms(crate::app::now_ms() - 86_400_000).0.to_string() },
            // A message request (someone you don't share a server with).
            { "id": DM_REQUEST.to_string(), "type": 1, "recipients": [user(CORRO)], "is_message_request": true,
              "last_message_id": Id::from_timestamp_ms(crate::app::now_ms() - 300_000).0.to_string() },
        ],
        "merged_members": [
            [{ "user_id": ME.to_string(), "roles": [] }],
            [{ "user_id": ME.to_string(), "roles": [], "communication_disabled_until": timed_out }],
        ],
        "user_settings": {},
        // Unread channels and mention badges.
        "read_state": [
            { "id": C_RENCORD.to_string(), "last_message_id": "1", "mention_count": 2 },
            { "id": DM_GROUP.to_string(), "last_message_id": "1", "mention_count": 1 },
        ],
        "presences": [
            { "user": { "id": FERRIS.to_string() }, "status": "online", "activities": [
                { "type": 4, "name": "Custom Status", "state": "rewriting it in Rust", "emoji": { "name": "🦀" } } ] },
            { "user": { "id": CLIPPY.to_string() }, "status": "idle", "activities": [
                { "type": 0, "name": "Visual Studio Code" }, clippy_spotify() ] },
            { "user": { "id": CORRO.to_string() }, "status": "dnd", "activities": [corro_game()] },
        ],
        "relationships": [
            { "id": FERRIS.to_string(), "type": 1, "user": user(FERRIS) },
            { "id": CLIPPY.to_string(), "type": 1, "user": user(CLIPPY) },
            { "id": CORRO.to_string(), "type": 3, "user": user(CORRO) },
            { "id": BLOCKED.to_string(), "type": 2, "user": user(BLOCKED) },
        ],
        "friend_suggestion_count": 1,
        "sessions": [{ "session_id": "all", "status": "online" }],
    })
}

/// The member list Discord would stream for a server (grouped by hoisted role).
fn member_list(guild: u64) -> Value {
    let presence = |id: u64, status: &str, activities: Value| json!({ "user": { "id": id.to_string() }, "status": status, "activities": activities });
    let member = |id: u64, status: &str, activities: Value| json!({ "member": {
        "user": user(id), "roles": member_roles(id, guild), "presence": presence(id, status, activities),
        // Clippy boosts the server (the gem after the name).
        "premium_since": if id == CLIPPY { json!("2026-03-04T18:00:00+00:00") } else { Value::Null },
    } });
    let group = |id: String, count: u32| json!({ "group": { "id": id, "count": count } });
    let role = |i: usize| (if guild == G_RUST { ROLES[i].0 } else { ROLES[i].1 }).to_string();
    let items = json!([
        group(role(0), 1),
        member(FERRIS, "online", json!([{ "type": 4, "name": "Custom Status", "state": "rewriting it in Rust", "emoji": { "name": "🦀" } }])),
        group(role(1), 1),
        member(CLIPPY, "idle", json!([{ "type": 0, "name": "Visual Studio Code" }, clippy_spotify()])),
        group(role(2), 1),
        member(CORRO, "dnd", json!([corro_game()])),
        group(role(3), 1),
        member(BOT, "online", json!([{ "type": 0, "name": "with crabs" }])),
        group("online".into(), 1),
        member(ME, "online", json!([{ "type": 4, "name": "Custom Status", "state": "rewriting it in Rust", "emoji": { "name": "🦀" } }])),
    ]);
    json!({
        "guild_id": guild.to_string(), "id": "everyone", "member_count": 5, "online_count": 5,
        "ops": [{ "op": "SYNC", "range": [0, 99], "items": items }],
    })
}

/// Dev aid (`RUSTCORD_DEMO_BLANK=1`): an account with nothing in it but
/// three servers, empty channels and you. Settings → Appearance → UI Themes
/// shows RustCord like this (see `ui_theme.rs`).
fn blank() -> bool {
    static BLANK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *BLANK.get_or_init(|| crate::diagnostics::dev_var_os("RUSTCORD_DEMO_BLANK").is_some())
}

/// You, without the demo's tag, name style or status.
fn blank_me() -> Value {
    json!({ "id": ME.to_string(), "username": "you", "global_name": "You", "avatar": null, "discriminator": "0001" })
}

/// The blank account's READY: Discord's "Friends", "Gaming" and "Study
/// Group" server templates, the first one open (it takes the ids of the
/// demo's first server and its #general, which a test window opens).
fn blank_ready() -> Value {
    let quiet = |id: u64, kind: u8, name: &str, parent: Option<u64>, position: i32| {
        json!({ "id": id.to_string(), "type": kind, "name": name, "position": position, "parent_id": parent.map(|p| p.to_string()), "permission_overwrites": [] })
    };
    let server = |id: u64, name: &str, channels: Value| {
        json!({ "id": id.to_string(), "name": name, "icon": null, "owner_id": ME.to_string(),
            "roles": [{ "id": id.to_string(), "name": "@everyone", "permissions": "3072", "position": 0 }], "channels": channels })
    };
    let (gaming, study) = (61, 62);
    json!({
        "v": 9,
        "user": blank_me(),
        "session_id": "demo",
        "guilds": [
            server(G_RUST, "Friends", json!([
                quiet(63, 4, "Text Channels", None, 0),
                quiet(C_GENERAL, 0, "general", Some(63), 0),
                quiet(64, 0, "games", Some(63), 1),
                quiet(65, 0, "music", Some(63), 2),
                quiet(66, 4, "Voice Channels", None, 1),
                quiet(67, 2, "Lounge", Some(66), 0),
                quiet(68, 2, "Stream Room", Some(66), 1),
            ])),
            server(gaming, "Gaming", json!([quiet(69, 4, "Text Channels", None, 0), quiet(70, 0, "general", Some(69), 0)])),
            server(study, "Study Group", json!([quiet(71, 4, "Text Channels", None, 0), quiet(72, 0, "general", Some(71), 0)])),
        ],
        "private_channels": [],
        "merged_members": [[{ "user_id": ME.to_string(), "roles": [] }], [{ "user_id": ME.to_string(), "roles": [] }], [{ "user_id": ME.to_string(), "roles": [] }]],
        "user_settings": {},
        "read_state": [],
        "presences": [],
        "relationships": [],
        "sessions": [{ "session_id": "all", "status": "online" }],
    })
}

/// The blank account's member list: you, online.
fn blank_member_list(guild: u64) -> Value {
    let me = json!({ "member": { "user": blank_me(), "roles": [], "presence": { "user": { "id": ME.to_string() }, "status": "online", "activities": [] } } });
    json!({
        "guild_id": guild.to_string(), "id": "everyone", "member_count": 1, "online_count": 1,
        "ops": [{ "op": "SYNC", "range": [0, 99], "items": [{ "group": { "id": "online", "count": 1 } }, me] }],
    })
}

fn demo_settings() -> discord::settings_proto::UserSettings {
    use discord::settings_proto::{CustomStatus, Favorite, Folder, UserSettings};
    let mut s = UserSettings::new(
        vec![Folder {
            id: Some(1),
            name: Some("Rust Stuff".into()),
            color: Some(0xE8590C),
            guild_ids: vec![Id(G_RUST), Id(G_VEN)],
        }],
        "online",
        Some(CustomStatus { text: "rewriting it in Rust".into(), emoji_name: Some("🦀".into()), ..Default::default() }),
    );
    // A pinned DM, two favourite channels and a Favourites category.
    let fav = |id: u64, nickname: Option<&str>, category: bool, position: u32, parent: Option<u64>| Favorite {
        id: Id(id),
        nickname: nickname.map(String::from),
        category,
        position,
        parent_id: parent.map(Id),
        collapsed: false,
    };
    s.favorites.channels = vec![
        fav(DM_CLIPPY, None, false, 0, None),
        fav(C_GENERAL, Some("💬・talking"), false, 1, None),
        fav(900, Some("Channels"), true, 2, None),
        fav(C_THEMES, None, false, 3, Some(900)),
    ];
    s
}

/// Clippy's Spotify, three minutes into a song (its Listen Along party).
fn clippy_spotify() -> Value {
    let start = crate::app::now_ms() - 180_000;
    json!({ "type": 2, "name": "Spotify", "details": "Never Gonna Give You Up", "state": "Rick Astley",
        "sync_id": "4cOdK2wGLETKBW3PvgPWqT", "party": { "id": format!("spotify:{CLIPPY}") },
        "timestamps": { "start": start, "end": start + 213_000 },
        "assets": { "large_image": "spotify:ab67616d0000b2735755e164993798e0c9ef7d7a", "large_text": "Whenever You Need Somebody" } })
}

/// Corro's game, 25 minutes in, two of four in the party (the party their
/// game invite in #links is for), on desktop, Xbox, PlayStation and phones.
fn corro_game() -> Value {
    json!({ "type": 0, "name": "Crab Rave Racing", "application_id": "1400000000000000001", "details": "Desert Circuit",
        "party": { "id": "crab-party", "size": [2, 4] }, "timestamps": { "start": crate::app::now_ms() - 1_500_000 },
        "supported_platforms": ["desktop", "xbox", "ps5", "android", "ios"] })
}

/// Scripted history per channel, oldest → newest.
fn script(channel: u64) -> &'static [(u64, &'static str)] {
    match channel {
        C_GENERAL => &[
            (FERRIS, "Welcome to **RustCord** 🦀 a native Discord client written in Rust. No Electron, no web runtime."),
            (CLIPPY, "It looks like you're trying to chat. Would you like help with that?"),
            (CORRO, "**Rencord** is RustCord's built-in mod system, RustCord's own take on Vencord. Open ⚙️ → *Rencord Plugins* to toggle things."),
            (FERRIS, "Markdown works: *italics*, __underline__, ~~strike~~, `inline code`, ||spoilers (click me)|| and [masked links](https://www.rust-lang.org)."),
            (CLIPPY, "```rust\nfn main() {\n    println!(\"Hello from RustCord!\");\n}\n```"),
            (CORRO, "> quotes render too\n- and so do\n- bullet lists\n-# and subtext"),
            (FERRIS, "Try sending a link like https://example.com/page?id=42&utm_source=newsletter&fbclid=IwAR0abc and **ClearURLs** strips the trackers before it's sent."),
            (CLIPPY, "Keep watching this channel: people here edit and delete messages a lot. **MessageLogger** keeps them visible 👀"),
            (FERRIS, "[[img]] new profile picture, thoughts?"),
            (CORRO, "Click anyone's name or avatar for their profile. Right-click a message for the full menu."),
            (FERRIS, "[[thread]] Plugin ideas? The thread below has them."),
            (BOT, "Say `ping` and I'll answer."),
            (CLIPPY, "[[gifv]]"),
            (BOT, "[[token]]"),
            (CORRO, "[[sticker:823974530686648440:3:Screaming]]"),
        ],
        C_RENCORD => &[
            (CORRO, "# Writing a Rencord plugin"),
            (CORRO, "Implement the `Plugin` trait. Hooks: `before_send`, `before_edit`, `message_create`, `message_update`, `message_delete`, `typing`, `message_actions`."),
            (FERRIS, "Settings are declarative (`SettingDef::bool`, `::text`, `::select`) and RustCord renders the UI for you, like Vencord's `definePluginSettings`."),
            (CLIPPY, "A plugin that panics gets disabled instead of crashing the client."),
            (BLOCKED, "have you considered a garbage collector"),
            (BLOCKED, "it would make all of this so much simpler"),
            (FERRIS, "[[fwd]] Welcome to **RustCord** 🦀 a native Discord client written in Rust."),
        ],
        C_LINKS => &[
            (FERRIS, "https://www.rust-lang.org"),
            (BOT, "[[embed:rich]]"),
            (CORRO, "Mentions: <@1001> <@1002> <#12> <#13> @everyone and ||a spoiler that is long enough to show its rounded corners|| plus <t:1700000000:R>"),
            (FERRIS, "[[embed:link]]"),
            (CLIPPY, "[[embed:article]]"),
            (BOT, "[[embed:gallery]]"),
            (CORRO, "[[embed:spoiler]]"),
            (FERRIS, "[[video]]"),
            (CLIPPY, "[[embed:vimeo]]"),
            (CORRO, "[[embed:soundcloud]]"),
            (FERRIS, "[[embed:spotify]]"),
            (CLIPPY, "[[embed:mp4]]"),
            (CORRO, "[[attvideo]]"),
            (FERRIS, "[[atttext]]"),
            (CLIPPY, "[[attaudio]]"),
            (FERRIS, "[[attpics]]"),
            (CORRO, "[[nsfw:one]]"),
            (CLIPPY, "[[nsfw:mosaic]]"),
            (FERRIS, "[[nsfw:embed]]"),
            (CLIPPY, "<https://github.com/Vendicated/Vencord> (Vencord, the inspiration)"),
            (CORRO, "egui: https://github.com/emilk/egui"),
            // Invite cards: a server you're not in, one you are, a voice
            // channel's, a group DM's, and one that has expired.
            (FERRIS, "come hang out with us https://discord.gg/crab-club"),
            (CORRO, "our own server: discord.gg/rust-lounge"),
            (CLIPPY, "voice tonight https://discord.com/invite/voice-nook and the group chat https://discord.gg/crab-rave"),
            (FERRIS, "this one's old https://discord.gg/expired-invite"),
            // Activity invites: Clippy's Spotify (still on), Ferris's (over),
            // Ferris's game invite that has expired and Corro's (still on).
            (CLIPPY, "[[listen]]"),
            (FERRIS, "[[listen]]"),
            (FERRIS, "[[gameinvite:over]]"),
            (CLIPPY, "[[oldlink]]"),
            (CORRO, "[[gameinvite]]"),
            (FERRIS, "[[gamemention]]"),
            (CORRO, "[[emojireply]]"),
            (CLIPPY, "[[join]]"),
        ],
        C_GIFS => &[
            (FERRIS, "[[gifv:xT9IgG50Fb7Mi0prBC]]"),
            (CLIPPY, "[[gifv:JIX9t2j0ZTN9S]]"),
            (CORRO, "[[gif:13CoXDiaCcCoyk]]"),
            (FERRIS, "[[gifv:3oEjI6SIIHBdRxXI40]]"),
            (CLIPPY, "[[gifv:l0MYt5jPR6QX5pnqM]]"),
            (CORRO, "[[gif:mlvseq9yvZhba]]"),
            (FERRIS, "[[gifv:26ufdipQqU2lhNA4g]]"),
            (CLIPPY, "[[gifv:3o7abKhOpu0NwenH3O]]"),
            (CORRO, "[[gif:11sBLVxNs7v6WA]]"),
            (FERRIS, "[[gifv:3oriO0OEd9QIDdllqo]]"),
            (CLIPPY, "[[gif:JIX9t2j0ZTN9S]]"),
            (CORRO, "[[gifv:13CoXDiaCcCoyk]]"),
        ],
        // One sticker of each kind (PNG and GIF from this server, APNG from a
        // public server you're not in, Lottie from a Discord pack), the
        // animated ones last so they're in view.
        C_STICKERS => &[
            (CORRO, "[[sticker:865264423663697941:1:DogChamp]]"),
            (FERRIS, "[[sticker:859902015018237973:2:CaughtIn4k]]"),
            (CLIPPY, "[[sticker:1317593362869522502:4:TurtleDance]]"),
            (CORRO, "[[sticker:823974530686648440:3:Screaming]]"),
        ],
        C_VEN_CHAT => &[
            (FERRIS, "Coming from Vencord? Your favourite plugins can be ported to Rencord."),
            (CORRO, "So far: **MessageLogger** and **ClearURLs**."),
        ],
        C_THEMES => &[
            (CLIPPY, "Themes: ⚙ → **Themes**, then paste a Vencord/BetterDiscord theme URL."),
            (CLIPPY, "RustCord can't run CSS, but it translates the theme's color variables (`--background-primary`, `--text-normal`, `--brand-experiment`, …) into native colors."),
            (FERRIS, "QuickCSS works the same way: `:root { --brand-experiment: #e8590c; }`"),
        ],
        DM_FERRIS => &[
            (FERRIS, "hey! this is a DM. In demo mode everything is simulated locally 🦀"),
        ],
        DM_GROUP => &[
            (CORRO, "crab rave at 8?"),
            (FERRIS, "🦀🦀🦀"),
        ],
        DM_CLIPPY => &[
            (CLIPPY, "It looks like you're writing a Discord client. Need a hand?"),
            (CLIPPY, "[[video]]"),
        ],
        DM_REQUEST => &[
            (CORRO, "hey, saw your crate on crates.io, got a minute?"),
        ],
        DM_SYSTEM => &[
            (SYSTEM, "**Welcome to Discord!** This is where official notifications about your account show up."),
        ],
        _ => &[],
    }
}

const FILLER: &[(u64, &str)] = &[
    (FERRIS, "anyone tried the new borrow checker diagnostics?"),
    (CORRO, "unsafe { fun() }"),
    (CLIPPY, "`clone()` on a Copy type? I'll allow it this time."),
    (FERRIS, "fearless concurrency, fearful deadlines"),
    (CORRO, "cargo build --release and go make a coffee"),
    (CLIPPY, "have you considered adding more lifetimes"),
];

/// Who's in Hangout: Clippy, and with RUSTCORD_DEV_CALL (a pretend call, for
/// looking at a fuller one) Ferris (muted), Corro (deafened) and the bot too.
fn hangout_voice() -> Value {
    let state = |id: u64, mute: bool, deaf: bool| json!({ "user_id": id.to_string(), "channel_id": C_HANGOUT.to_string(), "self_mute": mute, "self_deaf": deaf });
    let mut people = vec![state(CLIPPY, false, false)];
    if crate::diagnostics::dev_var_os("RUSTCORD_DEV_CALL").is_some() {
        people.extend([state(FERRIS, true, false), state(CORRO, true, true), state(BOT, false, false)]);
    }
    Value::Array(people)
}

const MESSAGE_GAP_MS: u64 = 170_000;
const PAGE: u64 = 50;

/// A newest-first page of fake history, ending before `before`.
/// When the demo's history ends: fixed for the session, so a page asked for
/// later (a jump's, the ones after it) has the same messages as earlier ones.
fn history_now() -> u64 {
    static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *START.get_or_init(crate::app::now_ms)
}

/// #ideas' posts and their first messages, as Discord's search answers.
fn forum_posts() -> Value {
    let posts = [
        (CORRO, "Crab themed cursors", "a **crab** for every state <:cry:1126160979865120818><a:partyblob:392938283556143104>"),
        (FERRIS, "A dark mode for the light mode", "for <@1002>, who keeps asking 🦀"),
    ];
    let (mut threads, mut firsts) = (Vec::new(), Vec::new());
    for (i, (author, name, text)) in posts.into_iter().enumerate() {
        let at = history_now() - (i as u64 + 1) * 3_600_000;
        let id = Id::from_timestamp_ms(at).0;
        threads.push(json!({
            "id": id.to_string(), "type": 11, "name": name, "guild_id": G_RUST.to_string(), "parent_id": C_IDEAS.to_string(),
            "owner_id": author.to_string(), "message_count": 0, "last_message_id": id.to_string(),
            "thread_metadata": { "archived": false, "archive_timestamp": iso(at), "auto_archive_duration": 4320, "locked": false },
        }));
        firsts.push(message(id, id, author, text));
    }
    json!({ "threads": threads, "first_messages": firsts, "has_more": false })
}

/// A channel's whole scripted history, newest first (the newest page, then
/// each older one until there are no more).
fn history_chain(channel: u64) -> Vec<Value> {
    let mut all = history(channel, None);
    while let Some(oldest) = all.last().and_then(|m| m["id"].as_str()?.parse::<u64>().ok()) {
        let older = history(channel, Some(oldest));
        if older.is_empty() {
            break;
        }
        all.extend(older);
    }
    all
}

/// The page Discord would send for a jump to `target` (30 around it) or for
/// what comes after `after` (the 50 oldest newer ones), newest first.
fn history_page(channel: u64, around: Option<u64>, after: Option<u64>) -> Vec<Value> {
    let chain = history_chain(channel);
    let id = |m: &Value| m["id"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    if let Some(target) = around {
        let at = chain.iter().position(|m| id(m) <= target).unwrap_or(chain.len());
        return chain[at.saturating_sub(14)..(at + 16).min(chain.len())].to_vec();
    }
    let newer: Vec<Value> = chain.into_iter().filter(|m| after.is_some_and(|a| id(m) > a)).collect();
    let n = newer.len();
    newer[n.saturating_sub(PAGE as usize)..].to_vec()
}

fn history(channel: u64, before: Option<u64>) -> Vec<Value> {
    let now = history_now();
    let end = before.map(|b| Id(b).timestamp_ms()).unwrap_or(now - 30_000);
    // (#general's filler is hours apart, so it goes a few pages back: enough
    // for a jump to an old message to land past what's loaded.)
    let span = if channel == C_GENERAL { 5 * 3_600_000 } else { MESSAGE_GAP_MS };
    let depth = (now.saturating_sub(end)) / (PAGE * span);
    if depth >= 3 {
        return Vec::new();
    }
    let lines = script(channel);
    if lines.is_empty() {
        return Vec::new();
    }
    let count = if channel == C_GENERAL || before.is_some() { PAGE } else { lines.len() as u64 };
    // Scripted lines are minutes apart; older filler is hours apart so the
    // history spans several days (and date dividers show up).
    let scripted = if before.is_none() { lines.len() as u64 } else { 0 };
    (0..count)
        .map(|k| {
            let ts = if k < scripted {
                end - (k + 1) * MESSAGE_GAP_MS
            } else {
                end - scripted * MESSAGE_GAP_MS - (k + 1 - scripted) * 5 * 3_600_000
            };
            let id = Id::from_timestamp_ms(ts).0 + k;
            let (author, text) = if before.is_none() && (k as usize) < lines.len() {
                lines[lines.len() - 1 - k as usize]
            } else {
                FILLER[(k as usize + depth as usize) % FILLER.len()]
            };
            message(id, channel, author, text)
        })
        .collect()
}

/// "form": the bot answers with a form, as an app's modal arrives
/// (`INTERACTION_MODAL_CREATE`): a required and an optional text field,
/// and a file field for up to three pictures.
fn demo_form(channel: Id) -> Value {
    json!({
        "id": "1", "custom_id": "confession", "title": "Confession", "channel_id": channel.to_string(),
        "application": { "id": BOT.to_string(), "name": "Rencord Bot", "icon": null },
        "components": [
            { "type": 18, "id": 1, "label": "Your confession", "component": { "type": 4, "id": 2, "custom_id": "text", "style": 2, "required": true, "max_length": 2000 } },
            { "type": 18, "id": 3, "label": "Link", "description": "Optional.", "component": { "type": 4, "id": 4, "custom_id": "url", "style": 1 } },
            { "type": 18, "id": 5, "label": "Pictures", "component": { "type": 19, "id": 6, "custom_id": "pictures", "min_values": 0, "max_values": 3, "required": false, "file_types": ["image"] } },
        ],
    })
}

/// What Discord would answer to looking up the demo's invites: (status, body).
fn invite_lookup(code: &str) -> (u16, Value) {
    let server = |id: u64, name: &str, features: Value, channel: Value, members: u64, online: u64| {
        json!({
            "type": 0, "code": code, "expires_at": null,
            "guild": { "id": id.to_string(), "name": name, "icon": null, "splash": null, "banner": null, "description": null, "features": features, "verification_level": 1 },
            "guild_id": id.to_string(), "channel": channel,
            "inviter": user(FERRIS), "approximate_member_count": members, "approximate_presence_count": online,
        })
    };
    match code {
        "crab-club" => {
            let mut v = server(70, "Crab Club", json!(["COMMUNITY", "DISCOVERABLE"]), json!({ "id": "71", "name": "welcome", "type": 0 }), 48_213, 5_120);
            v["profile"] = json!({
                "id": "70", "name": "Crab Club", "icon_hash": null, "member_count": 48_213, "online_count": 5_120,
                "description": "A friendly place for Rustaceans: help, show-and-tell and the weekly crab rave.",
                "brand_color_primary": "#e8590c", "tag": "CRAB", "badge_hash": null, "custom_banner_hash": null,
                "traits": [
                    { "emoji_name": "🦀", "label": "Rust", "position": 0 }, { "emoji_name": "🛠️", "label": "Help", "position": 1 },
                    { "emoji_name": "🎉", "label": "Events", "position": 2 }
                ],
                "visibility": 1, "features": ["DISCOVERABLE"],
            });
            (200, v)
        }
        "rust-lounge" => (200, server(G_RUST, "Rust Lounge", json!([]), json!({ "id": C_GENERAL.to_string(), "name": "general", "type": 0 }), 1_024, 117)),
        "voice-nook" => (200, server(72, "Voice Nook", json!([]), json!({ "id": "73", "name": "Lounge", "type": 2 }), 312, 40)),
        "crab-rave" => (200, json!({
            "type": 1, "code": code, "expires_at": null,
            "channel": { "id": DM_GROUP.to_string(), "type": 3, "name": "crab rave planning", "icon": null, "recipients": [{ "username": "ferris" }, { "username": "corro" }] },
            "inviter": user(CORRO), "approximate_member_count": 3,
        })),
        _ => (404, json!({ "message": "Unknown Invite", "code": 10006 })),
    }
}

fn dispatch(em: &Emitter, name: &str, data: Value) {
    em.emit(Event::Gateway(GatewayEvent::Dispatch { name: name.into(), data }));
}

enum Then {
    Nothing,
    Edit(&'static str),
    Delete,
}

/// What the fake server remembers: every message it produced (so replies and
/// forwards can include the original, like Discord does) and uploaded files.
#[derive(Default)]
struct DemoState {
    messages: std::sync::Mutex<std::collections::HashMap<u64, Value>>,
    files: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
    /// Each channel's pins, newest first (filled on first use).
    pins: std::sync::Mutex<std::collections::HashMap<u64, Vec<Value>>>,
}

impl DemoState {
    fn remember(&self, v: &Value) {
        if let Some(id) = Id::from_value(&v["id"]) {
            if let Ok(mut m) = self.messages.lock() {
                m.insert(id.0, v.clone());
            }
        }
    }

    fn get(&self, id: Id) -> Option<Value> {
        self.messages.lock().ok()?.get(&id.0).cloned()
    }

    /// The channel's pins after pinning / unpinning `change` (None: just
    /// list them). Until you change them, the first two scripted messages
    /// of the channel are "pinned".
    fn pins(&self, channel: Id, change: Option<(Id, bool)>) -> Vec<Value> {
        let Ok(mut all) = self.pins.lock() else { return Vec::new() };
        let list = all.entry(channel.0).or_insert_with(|| {
            let mut first: Vec<Value> = history(channel.0, None).into_iter().rev().take(2).collect();
            first.iter_mut().for_each(|v| v["pinned"] = json!(true));
            first
        });
        if let Some((msg, pinned)) = change {
            list.retain(|v| Id::from_value(&v["id"]) != Some(msg));
            if let Some(mut v) = self.get(msg).filter(|_| pinned) {
                v["pinned"] = json!(true);
                list.insert(0, v);
            }
        }
        list.clone()
    }
}

/// Background chatter in #general that exercises MessageLogger.
async fn live_script(em: Emitter, ids: Arc<IdGen>, state: Arc<DemoState>) {
    let lines: &[(u64, &str, Then)] = &[
        (FERRIS, "just shipped a release build, it idles at 60 MB of RAM 📉", Then::Edit("just shipped a release build, it idles at 45 MB of RAM 📉 (measured properly this time)")),
        (CORRO, "i'm going to delete this message before anyone sees it", Then::Delete),
        (CLIPPY, "fun fact: egui redraws only when something changes", Then::Nothing),
        (FERRIS, "teh borrow checker is my friend", Then::Edit("the borrow checker is my friend")),
        (CORRO, "transmute go brrr", Then::Delete),
        (CLIPPY, "remember to run `cargo clippy` 📎", Then::Nothing),
    ];
    let mut i = 0usize;
    loop {
        sleep(Duration::from_secs(8)).await;
        let (author, text, then) = &lines[i % lines.len()];
        i += 1;
        dispatch(&em, "TYPING_START", json!({ "channel_id": C_GENERAL.to_string(), "user_id": author.to_string() }));
        sleep(Duration::from_secs(2)).await;
        let id = ids.next();
        let v = message(id, C_GENERAL, *author, text);
        state.remember(&v);
        dispatch(&em, "MESSAGE_CREATE", v);
        sleep(Duration::from_secs(5)).await;
        match then {
            Then::Nothing => {}
            Then::Edit(new) => dispatch(&em, "MESSAGE_UPDATE", json!({
                "id": id.to_string(), "channel_id": C_GENERAL.to_string(), "guild_id": G_RUST.to_string(),
                "content": new, "edited_timestamp": iso(crate::app::now_ms()),
            })),
            Then::Delete => dispatch(&em, "MESSAGE_DELETE", json!({
                "id": id.to_string(), "channel_id": C_GENERAL.to_string(), "guild_id": G_RUST.to_string(),
            })),
        }
    }
}

pub async fn run(mut rx: UnboundedReceiver<Command>, em: Emitter) {
    let ids = Arc::new(IdGen(AtomicU64::new(0)));
    let state = Arc::new(DemoState::default());
    let client = reqwest::Client::new();
    let mut started = false;
    // "Show that I use RustCord", as the pretend registry last heard it.
    let mut registry_share = true;

    while let Some(cmd) = rx.recv().await {
        match cmd {
            Command::Login { .. } => {
                em.emit(Event::Gateway(GatewayEvent::Connecting));
                sleep(Duration::from_millis(300)).await;
                if blank() {
                    let rail = [G_RUST, 61, 62].map(|id| discord::settings_proto::Folder { id: None, name: None, color: None, guild_ids: vec![Id(id)] });
                    em.emit(Event::Settings(discord::settings_proto::UserSettings::new(rail.to_vec(), "online", None)));
                    em.emit(Event::Gateway(GatewayEvent::Connected));
                    dispatch(&em, "READY", blank_ready());
                    continue;
                }
                em.emit(Event::Settings(demo_settings()));
                em.emit(Event::Gateway(GatewayEvent::Connected));
                dispatch(&em, "READY", ready());
                if !started {
                    started = true;
                    tokio::spawn(live_script(em.clone(), ids.clone(), state.clone()));
                }
            }
            Command::FetchMessages { channel, page } => {
                use crate::store::Page;
                let before = match page {
                    Page::Before(b) => Some(b),
                    _ => None,
                };
                let (em, state) = (em.clone(), state.clone());
                // (Dev aid: RUSTCORD_DEMO_HISTORY_MS slows older pages down, to
                // watch the stand-in messages while they load.)
                let wait = if before.is_some() { crate::diagnostics::dev_var("RUSTCORD_DEMO_HISTORY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(150) } else { 150 };
                tokio::spawn(async move {
                    sleep(Duration::from_millis(wait)).await;
                    let found = match page {
                        _ if blank() => Vec::new(),
                        Page::Around(m) => history_page(channel.0, Some(m.0), None),
                        Page::After(a) => history_page(channel.0, None, Some(a.0)),
                        _ => history(channel.0, before.map(|b| b.0)),
                    };
                    found.iter().for_each(|v| state.remember(v));
                    let msgs: Vec<Message> = found.iter().filter_map(|v| Message::deserialize(v).ok()).collect();
                    em.emit(Event::Messages { channel, page, result: Ok(msgs) });
                });
            }
            Command::FetchBytes(url) if url.starts_with("https://cdn.discordapp.com/soundboard-sounds/") => {
                em.emit(Event::Bytes { url, result: Ok(Arc::from(silent_sound())) });
            }
            Command::FetchBytes(url) => {
                let result = state
                    .files
                    .lock()
                    .ok()
                    .and_then(|f| f.get(&url).cloned())
                    .map(Arc::<[u8]>::from)
                    .ok_or_else(|| "file not found".to_string());
                em.emit(Event::Bytes { url, result });
            }
            Command::Send(out) => {
                let (em, ids, state) = (em.clone(), ids.clone(), state.clone());
                tokio::spawn(async move {
                    sleep(Duration::from_millis(120)).await;
                    let id = ids.next();
                    let mut v = message(id, out.channel_id.0, ME, &out.content);
                    v["nonce"] = json!(out.nonce);
                    if out.flags != 0 {
                        v["flags"] = json!(out.flags);
                    }
                    // Like Discord: replies carry the original, forwards carry a snapshot.
                    if let Some(r) = &out.message_reference {
                        let source = state.get(r.message_id);
                        v["message_reference"] = json!({
                            "type": r.kind, "message_id": r.message_id.to_string(),
                            "channel_id": r.channel_id.to_string(), "guild_id": r.guild_id.map(|g| g.to_string()),
                        });
                        match (r.kind, source) {
                            (0, Some(src)) => {
                                v["type"] = json!(19);
                                v["referenced_message"] = src;
                            }
                            (0, None) => v["type"] = json!(19),
                            (_, Some(src)) => {
                                v["message_snapshots"] = json!([{ "message": {
                                    "content": src["content"], "attachments": src["attachments"],
                                    "embeds": src["embeds"], "timestamp": src["timestamp"],
                                } }]);
                            }
                            (_, None) => {}
                        }
                    }
                    // Serve uploaded files back from memory so they show up in the demo.
                    let attachments: Vec<Value> = out
                        .uploads
                        .iter()
                        .enumerate()
                        .map(|(i, u)| {
                            let uri = format!("bytes://demo-upload/{}/{}", out.nonce, u.filename);
                            let bytes: Vec<u8> = u.read_all().map(|b| b.to_vec()).unwrap_or_default();
                            if let Some(ctx) = em.ctx() {
                                ctx.include_bytes(uri.clone(), bytes.clone());
                            }
                            if let Ok(mut f) = state.files.lock() {
                                f.insert(uri.clone(), bytes.clone());
                            }
                            let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
                                .with_guessed_format()
                                .ok()
                                .and_then(|r| r.into_dimensions().ok());
                            let mut a = json!({
                                "id": i.to_string(), "filename": u.filename, "size": bytes.len(),
                                "description": u.description,
                                "url": uri, "proxy_url": uri,
                                "content_type": dims.map(|_| "image/png"),
                                "width": dims.map(|d| d.0), "height": dims.map(|d| d.1),
                            });
                            // A voice message's recording, as Discord describes it.
                            if let Some(voice) = out.voice.as_ref().filter(|_| i == 0) {
                                a["duration_secs"] = json!(voice.duration_secs);
                                a["waveform"] = json!(voice.waveform);
                                a["content_type"] = json!("audio/ogg");
                            }
                            a
                        })
                        .collect();
                    if !attachments.is_empty() {
                        v["attachments"] = Value::Array(attachments);
                    }
                    state.remember(&v);
                    dispatch(&em, "MESSAGE_CREATE", v);
                    sleep(Duration::from_millis(1500)).await;
                    let (name, data) = reaction_event("MESSAGE_REACTION_ADD", out.channel_id, Id(id), FERRIS, "🦀");
                    dispatch(&em, &name, data);
                    if out.content.to_lowercase().contains("ping") {
                        dispatch(&em, "TYPING_START", json!({ "channel_id": out.channel_id.to_string(), "user_id": BOT.to_string() }));
                        sleep(Duration::from_millis(900)).await;
                        let mut reply = message(ids.next(), out.channel_id.0, BOT, "pong! 🏓");
                        reply["referenced_message"] = message(id, out.channel_id.0, ME, &out.content);
                        reply["type"] = json!(19);
                        dispatch(&em, "MESSAGE_CREATE", reply);
                    }
                    if out.content.trim().eq_ignore_ascii_case("form") {
                        dispatch(&em, "INTERACTION_MODAL_CREATE", demo_form(out.channel_id));
                    }
                });
            }
            Command::Edit { channel, id, content } => {
                dispatch(&em, "MESSAGE_UPDATE", json!({
                    "id": id.to_string(), "channel_id": channel.to_string(),
                    "guild_id": guild_of(channel.0).map(|g| g.to_string()),
                    "content": content, "edited_timestamp": iso(crate::app::now_ms()),
                }));
                em.emit(Event::MessageChanged { channel, msg: id, deleted: false, error: None });
            }
            Command::Delete { channel, id } => {
                dispatch(&em, "MESSAGE_DELETE", json!({ "id": id.to_string(), "channel_id": channel.to_string() }));
                em.emit(Event::MessageChanged { channel, msg: id, deleted: true, error: None });
            }
            Command::React { channel, msg, emoji, add, burst, .. } => {
                let event = if add { "MESSAGE_REACTION_ADD" } else { "MESSAGE_REACTION_REMOVE" };
                let (name, mut data) = reaction_event(event, channel, msg, ME, "");
                data["emoji"] = serde_json::to_value(&emoji).unwrap_or_default();
                data["burst"] = json!(burst);
                if burst {
                    data["burst_colors"] = json!(["#ffcc4d", "#664500"]);
                }
                dispatch(&em, &name, data);
            }
            Command::Pin { channel, msg, pinned } => {
                state.pins(channel, Some((msg, pinned)));
                dispatch(&em, "MESSAGE_UPDATE", json!({
                    "id": msg.to_string(), "channel_id": channel.to_string(), "pinned": pinned,
                }));
                dispatch(&em, "CHANNEL_PINS_UPDATE", json!({ "channel_id": channel.to_string(), "last_pin_timestamp": iso(crate::app::now_ms()) }));
            }
            Command::FetchProfile { user, guild } => {
                let em = em.clone();
                tokio::spawn(async move {
                    sleep(Duration::from_millis(200)).await;
                    let result = discord::model::UserProfile::deserialize(&profile(user.0, guild.map(|g| g.0)))
                        .map_err(|e| e.to_string());
                    em.emit(Event::Profile { user, guild, result });
                });
            }
            Command::OpenDm(user) => {
                let id = 3000 + user.0;
                em.emit(Event::DmOpened(json!({ "id": id.to_string(), "type": 1, "recipients": [crate::demo::user(user.0)] })));
            }
            Command::FetchTheme(url) => spawn_theme_fetch(client.clone(), url, em.clone()),
            Command::FetchThemeImports { quick, generation, css } => crate::backend::spawn_theme_imports(client.clone(), quick, generation, css, em.clone()),
            Command::FetchWallpaper { url, backdrop, view } => crate::backend::spawn_wallpaper_fetch(client.clone(), url, backdrop, view, em.clone()),
            Command::FetchSpotifyPage(src) => crate::backend::spawn_spotify_page(client.clone(), src, em.clone()),
            Command::FetchTextPreview(url) => {
                // The demo's text attachments: a Rust file and some Markdown.
                let text = if url.ends_with(".md") { DEMO_NOTES } else { DEMO_SOURCE };
                em.emit(Event::TextPreview { url, result: Ok((crate::ui::text_preview::decode(text.as_bytes(), false), 0)) });
            }
            Command::SubscribeMembers { guild, .. } => {
                dispatch(&em, "GUILD_MEMBER_LIST_UPDATE", if blank() { blank_member_list(guild.0) } else { member_list(guild.0) });
            }
            Command::FetchPins { channel, before } => {
                // (The demo's pins fit on one page.)
                let messages: Vec<Message> = if before.is_some() { Vec::new() } else { state.pins(channel, None).iter().filter_map(|v| Message::deserialize(v).ok()).collect() };
                em.emit(Event::Pins { channel, before, result: Ok(discord::http::PinsPage { messages, last_pinned_at: None, has_more: false }) });
            }
            Command::Search { query, filters, .. } => {
                // The words and who wrote it; the other filters aren't modelled.
                let q = filters.content.to_lowercase();
                let mut hits: Vec<Message> = state
                    .messages
                    .lock()
                    .map(|m| m.values().filter(|v| v["content"].as_str().is_some_and(|c| c.to_lowercase().contains(&q))).cloned().collect::<Vec<_>>())
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|v| Message::deserialize(v).ok())
                    .filter(|m| filters.author_id.is_empty() || filters.author_id.contains(&m.author.id))
                    .collect();
                // (Most Relevant: newest first, as nothing ranks the words here.)
                hits.sort_by_key(|m| std::cmp::Reverse(m.id));
                if filters.sort == discord::http::SearchSort::Oldest {
                    hits.reverse();
                }
                let total = hits.len() as u64;
                let page: Vec<Message> = hits.into_iter().skip(filters.offset as usize).take(discord::http::SEARCH_PAGE as usize).collect();
                em.emit(Event::Search { query, filters, result: Ok((total, page)) });
            }
            Command::RequestMembers { .. } | Command::SearchMembers { .. } => {}
            Command::StreamCreate { .. } | Command::StreamWatch(_) | Command::StreamDelete(_) | Command::StreamSetPaused { .. } => {}
            Command::GoLiveConnect { .. } | Command::WatchConnect { .. } => {}
            Command::MemberRole { .. }
            | Command::EditChannel { .. }
            | Command::DeleteChannel(_)
            | Command::CreateChannel { .. }
            | Command::GuildSettings { notify: None, .. }
            | Command::LeaveGuild(_) => {
                em.emit(Event::Info("Demo mode: nothing is changed on Discord.".into()));
            }
            // The demo has no account: a notification change stays as shown.
            Command::GuildSettings { notify: Some(guild), .. } => {
                em.emit(Event::Info("Demo mode: nothing is changed on Discord.".into()));
                em.emit(Event::GuildSettingsSaved { guild, error: None });
            }
            Command::LeaveGroup { channel, .. } => {
                dispatch(&em, "CHANNEL_DELETE", json!({ "id": channel.to_string(), "type": 3 }));
            }
            // A made-up player, so the controller can be tried without Spotify.
            // (Nothing playing in the blank account.)
            Command::Spotify(_) if blank() => em.emit(Event::SpotifyPlayer(Ok((None, Vec::new())))),
            Command::Spotify(request) => {
                use crate::backend::SpotifyRequest;
                use discord::spotify::{Command as Sp, Player, Playlist};
                static PLAYER: std::sync::Mutex<Option<Player>> = std::sync::Mutex::new(None);
                let mut p = PLAYER.lock().unwrap_or_else(|e| e.into_inner());
                let player = p.get_or_insert_with(|| Player {
                    playing: true,
                    track: "Crab Rave".into(),
                    artists: "Noisestorm".into(),
                    art: None,
                    progress_ms: 47_000,
                    duration_ms: 158_000,
                    shuffle: false,
                    repeat: "off".into(),
                    volume: Some(60),
                    device: Some("This PC".into()),
                    link: None,
                });
                match request {
                    SpotifyRequest::Playlists => {
                        let list = ["Ferris' Focus Mix", "Rewrite It In Rust Radio", "Borrow Checker Blues"]
                            .iter()
                            .map(|n| Playlist { name: (*n).into(), uri: format!("spotify:playlist:{n}"), image: None, link: String::new() })
                            .collect();
                        em.emit(Event::SpotifyMyPlaylists(Ok(list)));
                        continue;
                    }
                    SpotifyRequest::Do(cmd) => match cmd {
                        Sp::Play => player.playing = true,
                        Sp::Pause => player.playing = false,
                        Sp::Next | Sp::Previous | Sp::PlayContext(_) => player.progress_ms = 0,
                        Sp::Seek(ms) => player.progress_ms = ms,
                        Sp::Shuffle(on) => player.shuffle = on,
                        Sp::Repeat(m) => player.repeat = m,
                        Sp::Volume(v) => player.volume = Some(v),
                        Sp::Transfer(_) => {}
                    },
                    SpotifyRequest::State => {}
                }
                em.emit(Event::SpotifyPlayer(Ok((Some(player.clone()), Vec::new()))));
            }
            Command::AddServer { request, .. } => em.emit(Event::AddServer { request, result: Err("Demo mode: nothing is changed on Discord.".into()), captcha: None, code: None }),
            // The #links channel's invites, answered here (after a moment, so
            // the cards' loading state shows).
            Command::LookupInvite { key, .. } => {
                let em = em.clone();
                tokio::spawn(async move {
                    sleep(Duration::from_millis(700)).await;
                    let (status, body) = invite_lookup(crate::invites::base_code(&key));
                    em.emit(Event::InviteLookedUp { key, answer: crate::invites::Answer::Status { status, body, retry_after: None } });
                });
            }
            Command::CreateInvite { channel, .. } => em.emit(Event::Invite { channel, result: Ok("https://discord.gg/rustcord-demo".into()) }),
            Command::SendInvite { user, .. } => em.emit(Event::InviteSent { user, result: Ok(()) }),
            Command::Ignore { user, on } => em.emit(Event::Ignored { user, on, result: Ok(()) }),
            Command::AnswerRequest { channel, accept } => {
                if accept {
                    dispatch(&em, "CHANNEL_UPDATE", json!({ "id": channel.to_string(), "type": 1, "recipients": [user(CORRO)] }));
                } else {
                    dispatch(&em, "CHANNEL_DELETE", json!({ "id": channel.to_string(), "type": 1 }));
                }
            }
            Command::FetchRequestPreviews(_) | Command::FetchApps(_) => {}
            Command::FetchQuests | Command::EnrollQuest { .. } => {
                em.emit(Event::Quests(Err("Quests come from Discord, so they need a real account (this is the demo).".into())));
            }
            Command::FetchShop => em.emit(Event::Shop(Err("The Shop comes from Discord, so it needs a real account (this is the demo).".into()))),
            // (No call audio in the demo: the sound stops here, decoded.)
            Command::VoiceMicSound(sound) => log::info!("demo: a soundboard sound for the mic arrived ({} samples, {} ms)", sound.len(), sound.len() / 48),
            // Servers' soundboard sounds (op 31), asked for when the soundboard opens.
            Command::GatewaySend(v) if v["op"] == 31 => {
                for guild in v["d"]["guild_ids"].as_array().into_iter().flatten().filter_map(|g| g.as_str()?.parse::<u64>().ok()) {
                    dispatch(&em, "SOUNDBOARD_SOUNDS", guild_sounds(guild));
                }
            }
            Command::VoiceConnect { .. } | Command::VoiceDisconnect | Command::VoiceMoved(_) | Command::VoiceSelfState { .. } | Command::VoiceSuppress(_) | Command::Camera(_) | Command::SpotifyPoll { .. } | Command::SoundCloud { .. } | Command::VoiceUserVolume { .. } | Command::VoiceBitrate(_) | Command::GatewaySend(_) | Command::RpcUser(_) | Command::RpcActivities(_) | Command::DetectedGame(_) | Command::FetchDetectables(_) | Command::PresenceSettings(_) => {}
            Command::VoiceState { .. } => em.emit(Event::Error("Voice needs a real account (this is the demo).".into())),
            // Who reacted (the reaction tooltip).
            Command::Api { tag, .. } if tag.starts_with("remove-attachment:") => {
                em.emit(Event::Api { tag, result: Ok(json!({})) });
            }
            // Rencord Bot's /remind: its suggestions come back by the gateway a
            // moment later, as Discord sends them; running it posts the bot's answer.
            Command::Api { tag, path, body: Some(body), .. } if path == "/interactions" => {
                em.emit(Event::Api { tag, result: Ok(Value::Null) });
                let (em, ids, state) = (em.clone(), ids.clone(), state.clone());
                tokio::spawn(async move {
                    let options = body["data"]["options"].as_array().cloned().unwrap_or_default();
                    if body["type"] == 4 {
                        sleep(Duration::from_millis(250)).await;
                        let typed = options.iter().find(|o| o["focused"] == true).and_then(|o| o["value"].as_str()).unwrap_or_default().to_lowercase();
                        let choices: Vec<Value> = ["Stretch", "Drink water", "Check the oven", "Push the branch", "Feed the crab", "Reply to Ferris"]
                            .iter()
                            .filter(|s| s.to_lowercase().contains(&typed))
                            .map(|s| json!({ "name": s, "value": s.to_lowercase() }))
                            .collect();
                        dispatch(&em, "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE", json!({ "nonce": body["nonce"], "choices": choices }));
                        return;
                    }
                    sleep(Duration::from_millis(600)).await;
                    let channel = body["channel_id"].as_str().and_then(|c| c.parse().ok()).unwrap_or(C_GENERAL);
                    let said: Vec<String> = options.iter().map(|o| format!("{}: {}", o["name"].as_str().unwrap_or_default(), o["value"])).collect();
                    let mut v = message(ids.next(), channel, BOT, &format!("\u{23F0} Reminder set ({})", said.join(", ")));
                    v["type"] = json!(20);
                    v["interaction_metadata"] = json!({ "type": 2, "name": body["data"]["name"], "user": user(ME) });
                    state.remember(&v);
                    dispatch(&em, "MESSAGE_CREATE", v);
                });
            }
            // "@game": a few games whose names hold the words.
            Command::Api { tag, path, .. } if path.starts_with("/games/autocomplete?") => {
                let words = path.split("q=").nth(1).and_then(|q| q.split('&').next()).unwrap_or_default().replace("%20", " ");
                let games = [
                    ("1402418491272986635", "Minecraft", "166fbad351ecdd02d11a3b464748f66b", json!(["desktop", "mobile", "console"])),
                    ("1554947773751627928", "Minecraft Dungeons II", "02ed9486e57a3ba7a7fd4933258ee357", json!(["desktop", "console"])),
                    ("1410791091501928458", "Minecraft: Java Edition", "f6276125dd550f11bcd5f79fd283026c", json!(["desktop", "console"])),
                    ("1124352351269048370", "Minecraft Dungeons", "ad4a3e3a4e267728b7476a80261399f1", json!(["desktop", "console"])),
                ];
                let found: Vec<Value> = games
                    .iter()
                    .filter(|(_, name, _, _)| name.to_lowercase().contains(&words))
                    .map(|(id, name, icon, platforms)| json!({ "id": id, "name": name, "icon": icon, "platform_availability": platforms }))
                    .collect();
                em.emit(Event::Api { tag, result: Ok(Value::Array(found)) });
            }
            Command::Api { tag, path, .. } if path == "/friend-suggestions" => {
                em.emit(Event::Api { tag, result: Ok(json!([{ "suggested_user": user(SUGGESTED), "reasons": [{ "type": 1, "platform_type": "contacts", "name": "Gopher from work" }], "mutual_friends_count": 0 }])) });
            }
            Command::Api { tag, path, .. } if path.starts_with("/friend-suggestions/") => {
                em.emit(Event::Api { tag, result: Ok(Value::Null) });
            }
            Command::Api { tag, path, .. } if path.contains("/reactions/") => {
                em.emit(Event::Api { tag, result: Ok(json!([user(FERRIS), user(CLIPPY), user(CORRO)])) });
            }
            // A friend nickname: saved, and echoed back the way Discord's gateway does.
            Command::Api { tag, path, body, .. } if path.starts_with("/users/@me/relationships/") && body.as_ref().is_some_and(|b| b.get("nickname").is_some()) => {
                let id = path.rsplit('/').next().unwrap_or_default().to_string();
                let nickname = body.map(|b| b["nickname"].clone()).unwrap_or(Value::Null);
                em.emit(Event::Api { tag, result: Ok(Value::Null) });
                dispatch(&em, "RELATIONSHIP_UPDATE", json!({ "id": id, "type": 1, "nickname": nickname }));
            }
            // Saving account settings (the server list after a drag, favourite
            // GIFs, …): kept locally.
            Command::Api { tag, path, body: Some(_), .. } if path == "/users/@me/settings-proto/1" || path == "/users/@me/settings-proto/2" => em.emit(Event::Api { tag, result: Ok(json!({})) }),
            // Your linked accounts (Settings → Connections, and the /fortnite,
            // /spotify, /roblox… commands).
            Command::Api { tag, path, body: None, .. } if path.ends_with("/application-command-index") => {
                // Rencord Bot's commands in the demo servers: a slash command,
                // two for messages and one for people.
                let index = if path.starts_with("/guilds/") { demo_command_index() } else { json!({ "applications": [], "application_commands": [] }) };
                em.emit(Event::Api { tag, result: Ok(index) });
            }
            Command::Api { tag, path, .. } if path == "/users/@me/connections" => {
                em.emit(Event::Api {
                    tag,
                    result: Ok(json!([
                        { "type": "epicgames", "id": "e1", "name": "CrabbyBuilder", "visibility": 1, "verified": true },
                        { "type": "roblox", "id": "156", "name": "builderman", "visibility": 1, "verified": true },
                        { "type": "spotify", "id": "demo-you", "name": "You", "visibility": 1, "verified": true },
                        { "type": "youtube", "id": "UCdemo0000000000000000000", "name": "You Tube", "visibility": 0, "verified": true },
                        { "type": "steam", "id": "76561190000000000", "name": "crabby", "visibility": 1, "verified": true },
                        { "type": "github", "id": "9", "name": "you-dev", "visibility": 1, "verified": true },
                    ])),
                });
            }
            // The Nitro pages: no subscription or payment method, and Discord's
            // plans at its US prices.
            Command::Api { tag, path, body: None, .. } if path.starts_with("/users/@me/billing/") || path.starts_with("/store/published-listings/skus/") => {
                em.emit(Event::Api { tag, result: Ok(billing_api(&path)) });
            }
            // The Orbs the Nitro program gives a month.
            Command::Api { tag, path, body: None, .. } if path == "/users/@me/program-rewards" => {
                let reward = json!({ "reward_program": 0, "reward_amount": 250, "next_reward_date": "2026-12-21T00:00:00+00:00", "program_current_state": "active" });
                em.emit(Event::Api { tag, result: Ok(if demo_nitro().as_deref() == Some("2") { json!([reward]) } else { json!([]) }) });
            }
            // Bookmarks and reminders: two of #general's messages saved, one
            // reminder due in half an hour and one overdue.
            Command::Api { tag, path, .. } if path.starts_with("/users/@me/saved-messages") && !path.contains("/bookmarks") => {
                let msgs = history(C_GENERAL, None);
                let now = chrono::Utc::now();
                let reminders: Vec<Value> = [(2usize, 30i64), (4, -90)].iter().filter_map(|(i, mins)| msgs.get(*i).map(|m| saved_entry(m, Some(now + chrono::Duration::minutes(*mins))))).collect();
                let bookmarks: Vec<Value> = [1usize, 5].iter().filter_map(|i| msgs.get(*i)).map(|m| m["id"].clone()).collect();
                em.emit(Event::Api { tag, result: Ok(json!({ "reminders": reminders, "bookmark_ids": bookmarks })) });
            }
            Command::Api { tag, path, .. } if path.starts_with("/users/@me/saved-messages/bookmarks") => {
                let msgs = history(C_GENERAL, None);
                let results: Vec<Value> = [1usize, 5].iter().filter_map(|i| msgs.get(*i)).map(|m| saved_entry(m, None)).collect();
                em.emit(Event::Api { tag, result: Ok(json!({ "results": results, "has_more": false })) });
            }
            // Saving one: answered (and echoed by the "gateway") as Discord does.
            Command::ApiRaw { tag, method, path, body } if path.starts_with("/users/@me/saved-messages/") && method == reqwest::Method::PUT => {
                let mut ids = path.trim_start_matches("/users/@me/saved-messages/").split('/');
                let (channel, message) = (ids.next().unwrap_or_default().to_string(), ids.next().unwrap_or_default().to_string());
                let m = history(channel.parse().unwrap_or(C_GENERAL), None).into_iter().find(|m| m["id"].as_str() == Some(&message)).unwrap_or(Value::Null);
                let due = body.as_ref().and_then(|b| b["due_at"].as_str()).and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok()).map(|d| d.with_timezone(&chrono::Utc));
                let mut saved = saved_entry(&m, due);
                saved["save_data"]["channel_id"] = json!(channel);
                saved["save_data"]["message_id"] = json!(message);
                em.emit(Event::Api { tag, result: Ok(json!({ "status": 200, "body": saved.clone() })) });
                dispatch(&em, "SAVED_MESSAGE_CREATE", saved);
            }
            Command::Api { tag, method, path, .. } if path.starts_with("/users/@me/saved-messages/") && method == reqwest::Method::DELETE => {
                let mut ids = path.trim_start_matches("/users/@me/saved-messages/").split('/');
                let (channel, message) = (ids.next().unwrap_or_default().to_string(), ids.next().unwrap_or_default().to_string());
                em.emit(Event::Api { tag, result: Ok(Value::Null) });
                dispatch(&em, "SAVED_MESSAGE_DELETE", json!({ "channel_id": channel, "message_id": message }));
            }
            // The forum's posts, all of them active.
            Command::Api { tag, path, body: None, .. } if path.starts_with(&format!("/channels/{C_IDEAS}/threads/search")) => {
                let active = path.contains("archived=false");
                em.emit(Event::Api { tag, result: Ok(if active { forum_posts() } else { json!({ "threads": [], "first_messages": [], "has_more": false }) }) });
            }
            // One message waiting in the scheduler (tomorrow at 1 PM).
            Command::Api { tag, path, body: None, .. } if path == "/users/@me/scheduled-messages" => {
                let at = (chrono::Local::now().date_naive() + chrono::Duration::days(1)).and_hms_opt(13, 0, 0).and_then(|n| n.and_local_timezone(chrono::Local).earliest()).map(|t| t.with_timezone(&chrono::Utc)).unwrap_or_else(chrono::Utc::now);
                let ts = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                em.emit(Event::Api {
                    tag,
                    result: Ok(json!([{
                        "scheduled_message_id": "1500000000000000001", "user_id": ME.to_string(), "send_at_timestamp": ts, "state": 0,
                        "create_args": { "channel_id": C_GENERAL.to_string(), "content": "Don't forget the release notes!", "type": 0, "flags": 0 },
                        "message_preview": { "content": "Don't forget the release notes!", "author": user(ME) },
                    }])),
                });
            }
            Command::Api { tag, path, .. } if path == format!("/guilds/{G_ONBOARD}/onboarding") => {
                static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                let fail = crate::diagnostics::dev_var("RUSTCORD_DEV_ONBOARDING").is_ok_and(|v| v == "fail") && !FAILED.swap(true, std::sync::atomic::Ordering::Relaxed);
                em.emit(Event::Api { tag, result: if fail { Err("Network error".into()) } else { Ok(onboarding_prompts()) } });
            }
            Command::Api { tag, path, .. } if path == format!("/guilds/{G_ONBOARD}/roles/member-counts") => {
                em.emit(Event::Api { tag, result: Ok(json!({ G_ONBOARD.to_string(): 48_213, "86": 1_234, "87": 87 })) });
            }
            Command::Api { tag, path, .. } if path.starts_with(&format!("/guilds/{G_ONBOARD}/member-verification")) => {
                let rules = ["Be kind. No harassment, hate speech or personal attacks.", "Keep it on topic: **Rust** in #rust-help, projects in #show-and-tell.", "No spam or self-promotion without asking a moderator first.", "Don't share anyone's personal information.", "Follow Discord's [Community Guidelines](https://discord.com/guidelines)."];
                em.emit(Event::Api { tag, result: Ok(json!({ "version": "2026-12-16T12:00:00.000000+00:00", "description": "Crab Club's rules",
                    "form_fields": [{ "field_type": "TERMS", "label": "Read and agree to the server rules", "values": rules, "required": true }] })) });
            }
            Command::Api { tag, method, path, .. } if method == reqwest::Method::PUT && path == format!("/guilds/{G_ONBOARD}/requests/@me") => {
                em.emit(Event::Api { tag, result: Ok(json!({ "guild_id": G_ONBOARD.to_string(), "user_id": ME.to_string(), "application_status": "APPROVED", "status": "APPROVED" })) });
                dispatch(&em, "GUILD_MEMBER_UPDATE", json!({ "guild_id": G_ONBOARD.to_string(), "user": user(ME), "roles": [], "flags": 8, "pending": false, "joined_at": iso(crate::app::now_ms() - 60_000) }));
            }
            Command::Api { tag, method, path, body, .. } if method == reqwest::Method::POST && path == format!("/guilds/{G_ONBOARD}/onboarding-responses") => {
                let body = body.unwrap_or_default();
                // The roles the answers give come with Discord's member update.
                let picked: Vec<String> = body["onboarding_responses"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
                let mut roles = Vec::new();
                for p in onboarding_prompts()["prompts"].as_array().into_iter().flatten() {
                    for o in p["options"].as_array().into_iter().flatten() {
                        if o["id"].as_str().is_some_and(|id| picked.iter().any(|p| p == id)) {
                            roles.extend(o["role_ids"].as_array().into_iter().flatten().cloned());
                        }
                    }
                }
                em.emit(Event::Api { tag, result: Ok(body) });
                sleep(Duration::from_millis(400)).await;
                dispatch(&em, "GUILD_MEMBER_UPDATE", json!({ "guild_id": G_ONBOARD.to_string(), "user": user(ME), "roles": roles, "flags": 10, "pending": false, "joined_at": iso(crate::app::now_ms() - 60_000) }));
            }
            Command::Api { tag, path, .. } if path == "/users/@me/join-request-guilds" => {
                em.emit(Event::Api { tag, result: Ok(json!([{ "id": G_APPLIED.to_string(), "name": "Crab Club (invite only)", "icon": null, "splash": null, "features": ["MEMBER_VERIFICATION_MANUAL_APPROVAL"] }])) });
            }
            Command::Api { tag, path, .. } if path.starts_with("/users/@me/scheduled-messages/") => em.emit(Event::Api { tag, result: Ok(json!({})) }),
            // The sticker popout's lookups (#stickers).
            Command::Api { tag, path, .. } if path.starts_with("/stickers/") || path.starts_with("/sticker-packs?") => {
                em.emit(Event::Api { tag, result: sticker_api(&path) });
            }
            // The soundboard: Discord's sounds, and playing one to the call.
            Command::Api { tag, path, .. } if path == "/soundboard-default-sounds" => em.emit(Event::Api { tag, result: Ok(default_sounds()) }),
            Command::Api { tag, path, .. } if path.ends_with("/send-soundboard-sound") => em.emit(Event::Api { tag, result: Ok(Value::Null) }),
            Command::ApiRaw { tag, path, .. } if path.ends_with("/send-soundboard-sound") => em.emit(Event::Api { tag, result: Ok(json!({ "status": 204, "body": null })) }),
            Command::ApiGetsPaced(gets) => {
                for (tag, _) in gets {
                    em.emit(Event::Api { tag, result: Err("Needs a real account (this is the demo).".into()) });
                }
            }
            Command::Api { tag, .. } | Command::ApiRaw { tag, .. } | Command::ApiReason { tag, .. } | Command::ApiContext { tag, .. } | Command::ApiSolved { tag, .. } | Command::ApiUpload { tag, .. } | Command::StoreFiles { tag, .. } | Command::Account { tag, .. } => em.emit(Event::Api { tag, result: Err("Needs a real account (this is the demo).".into()) }),
            Command::SpotifyPlaylists => em.emit(Event::Api {
                tag: "spotify:playlists".into(),
                result: Ok(json!([
                    ["Crab Rave Essentials", "https://open.spotify.com/playlist/demo1"],
                    ["Compile Time Chill", "https://open.spotify.com/playlist/demo2"],
                ])),
            }),
            // The RustCord badge: you (since four months ago, on it now) and
            // Ferris (a year, not on it right now). With the setting off you
            // drop out of the list, like the real service does.
            Command::Registry { me, share, .. } => {
                registry_share = share;
                let now = crate::app::now_ms() / 1000;
                em.emit(Event::Registry(crate::registry::Answer { now, every: None, users: vec![(me, share.then_some((now - 122 * 86_400, now)))] }));
            }
            Command::RegistryLookup(users) => {
                let now = crate::app::now_ms() / 1000;
                let row = |id: Id| match id.0 {
                    ME if registry_share => Some((now - 122 * 86_400, now)),
                    FERRIS => Some((now - 365 * 86_400, now - 3 * 86_400)),
                    _ => None,
                };
                em.emit(Event::Registry(crate::registry::Answer { now, every: None, users: users.into_iter().map(|id| (id, row(id))).collect() }));
            }
            Command::SpotifyPlay { .. } => em.emit(Event::Error("Listen Along needs a real account (this is the demo).".into())),
            Command::SendFriendRequest { name, .. } => em.emit(Event::FriendRequest(Ok(name))),
            Command::FetchGuildProfile(guild) => {
                let (name, tag) = if guild.0 == G_VEN { ("Vencord-ish", "VEN") } else { ("Rust Lounge", "RUST") };
                let result = discord::model::GuildProfile::deserialize(&json!({
                    "id": guild.to_string(), "name": name, "member_count": 1024, "online_count": 117,
                    "description": "Native Discord clients and the crabs who build them.", "brand_color_primary": "#3BA5E8",
                    "tag": tag, "traits": [
                        { "emoji_name": "🦀", "label": "Rust" }, { "emoji_name": "🎨", "label": "Theming" },
                        { "emoji_name": "🧩", "label": "Plugins" }, { "emoji_name": "⚡", "label": "Speed" }, { "emoji_name": "🛠️", "label": "Tools" }
                    ],
                }))
                .map_err(|e| e.to_string());
                em.emit(Event::GuildProfile { guild, result });
            }
            // (The demo's history is short: all of it is "around" anything.)
            Command::FetchAround { tag, channel, .. } => em.emit(Event::Api { tag, result: Ok(Value::Array(history(channel.0, None))) }),
            Command::FetchMentions { before: Some(b), .. } => em.emit(Event::Mentions { before: Some(b), result: Ok(Vec::new()) }),
            Command::FetchMentions { .. } => {
                let mentions_me = |v: &Value| {
                    v["content"].as_str().is_some_and(|c| c.contains(&format!("<@{ME}>")) || c.contains("@everyone") || c.contains("@here"))
                };
                let mut found: Vec<Value> = history(C_GENERAL, None).into_iter().filter(|v| mentions_me(v)).collect();
                if let Ok(m) = state.messages.lock() {
                    found.extend(m.values().filter(|v| mentions_me(v)).cloned());
                }
                let mut msgs: Vec<Message> = found.iter().filter_map(|v| Message::deserialize(v).ok()).collect();
                msgs.sort_by_key(|m| std::cmp::Reverse(m.id));
                msgs.dedup_by_key(|m| m.id);
                msgs.truncate(25);
                em.emit(Event::Mentions { before: None, result: Ok(msgs) });
            }
            Command::FetchGifs(query) => {
                em.emit(Event::Gifs { query, result: Err("GIFs come from Discord, so they need a real account (this is the demo).".into()) });
            }
            Command::SetStatus { status, .. } => {
                dispatch(&em, "SESSIONS_REPLACE", json!([{ "session_id": "all", "status": status }]));
                em.emit(Event::StatusSaved { error: None });
            }
            Command::AddFriendSolved { .. } => {}
            Command::AcceptStranger { user: who } => {
                dispatch(&em, "RELATIONSHIP_ADD", json!({ "id": who.to_string(), "type": 1, "user": user(who.0) }));
            }
            Command::AcceptSuggestion { user: who } => {
                dispatch(&em, "RELATIONSHIP_ADD", json!({ "id": who.to_string(), "type": 4, "user": user(who.0) }));
                dispatch(&em, "FRIEND_SUGGESTION_DELETE", json!({ "suggested_user_id": who.to_string() }));
                em.emit(Event::RelationshipDone { user: who, ok: true });
            }
            Command::Relationship { user: who, add, .. } => {
                if add {
                    dispatch(&em, "RELATIONSHIP_ADD", json!({ "id": who.to_string(), "type": 1, "user": user(who.0) }));
                } else {
                    dispatch(&em, "RELATIONSHIP_REMOVE", json!({ "id": who.to_string(), "type": 1 }));
                }
                em.emit(Event::RelationshipDone { user: who, ok: true });
            }
            Command::PageRequest { request, wanted, reply } => crate::backend::page_request(request, wanted, reply),
            Command::Typing(_)
            | Command::Token(_)
            | Command::SubscribeGuild(_)
            | Command::Logout { .. }
            | Command::SessionOver
            | Command::EndSession { .. }
            | Command::Ack { .. }
            | Command::AckManual { .. }
            | Command::AckBulk(_)
            | Command::DeleteMention(_) => {}
        }
    }
}

/// A saved message as Discord's API gives it (`due`: a reminder's time).
fn saved_entry(m: &Value, due: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    json!({
        "message": m,
        "save_data": {
            "channel_id": m["channel_id"], "message_id": m["id"],
            "saved_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
            "author_summary": "", "channel_summary": "", "message_summary": "", "guild_id": 0, "author_id": 0, "notes": "",
            "due_at": due.map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        },
    })
}

/// The demo's text attachments.
const DEMO_SOURCE: &str = "use std::collections::HashMap;

/// A word count, the way the demo counts them.
pub fn count(text: &str) -> HashMap<&str, usize> {
    let mut words = HashMap::new();
    for word in text.split_whitespace() {
        *words.entry(word).or_insert(0) += 1;
    }
    words
}

fn main() {
    let text = \"the quick brown fox jumps over the lazy dog\";
    for (word, n) in count(text) {
        println!(\"{word}: {n}\");
    }
}
";
/// The demo's application-command-index: Rencord Bot's commands.
fn demo_command_index() -> Value {
    let app = "1500000000000000001";
    let cmd = |id: &str, kind: u8, name: &str, desc: &str| json!({ "id": id, "application_id": app, "version": "1", "type": kind, "name": name, "description": desc });
    json!({
        "applications": [{ "id": app, "name": "Rencord Bot", "icon": null }],
        "application_commands": [
            cmd("1500000000000000101", 1, "ping", "Check that the bot is awake"),
            cmd("1500000000000000102", 3, "Quote", ""),
            cmd("1500000000000000103", 3, "Translate", ""),
            cmd("1500000000000000104", 2, "Profile", ""),
            json!({
                "id": "1500000000000000105", "application_id": app, "version": "1", "type": 1,
                "name": "remind", "description": "Set a reminder",
                "options": [
                    { "type": 3, "name": "what", "description": "What to remind you of", "required": true, "autocomplete": true },
                    { "type": 4, "name": "minutes", "description": "How long to wait", "required": true, "min_value": 1, "max_value": 1440 },
                    { "type": 3, "name": "repeat", "description": "How often", "choices": [
                        { "name": "Never", "value": "never" }, { "name": "Every day", "value": "daily" }, { "name": "Every week", "value": "weekly" },
                    ] },
                    { "type": 6, "name": "for", "description": "Who to remind" },
                    { "type": 5, "name": "loud", "description": "Ping when it's time" },
                    { "type": 11, "name": "image", "description": "A picture to show" },
                ],
            }),
        ],
    })
}

const DEMO_NOTES: &str = "# Parser notes

- **Tokens** come first, then the tree.
- Keep spans so errors point at the code.

Next: `match` arms and *nicer* messages.
";
