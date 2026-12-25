//! Discord's Pop Out for server calls. The immediate viewport borrows the
//! live call and its textures, even while the main window shows another guild.

use crate::app::{RustCord, Screen};
use crate::style::{icon, icon_font};
use discord::model::Id;
use eframe::egui::{self, vec2, Align2, Color32, Context, Rect, Ui, ViewportId};

fn viewport() -> ViewportId {
    ViewportId::from_hash_of("call_popout")
}

pub(crate) struct CallPopout {
    pub(super) channel: Id,
    // Keep the builder stable. Feeding the OS position back into it during
    // a drag would ask winit to move the window again every frame.
    initial: Option<[f32; 4]>,
    popups: Popups,
}

/// These menus remember anchors and opening pass numbers in their own
/// window. Leave the main window's menus alone, including its mic menu.
#[derive(Default)]
struct Popups {
    motion: super::motion::State,
    press: super::press::State,
    voice: Option<super::voice_menu::VoiceMenu>,
    member: Option<super::moderation::Menu>,
    dialog: Option<super::moderation::Dialog>,
    menu_drawn: u64,
    board: Option<(Rect, u64)>,
    share: Option<crate::golive::SharePicker>,
    invite: Option<super::invite::InviteModal>,
    hide_video: Option<bool>,
    profile: Option<crate::features::ProfilePopout>,
    profile_more: Option<super::ProfileMore>,
    full_profile: Option<crate::features::FullProfile>,
    message: Option<crate::app::ContextMenu>,
    emoji: Option<crate::features::EmojiPicker>,
    gif: Option<crate::features::GifPicker>,
    reply: Option<crate::app::ReplyTarget>,
    editing: Option<crate::app::EditState>,
    compose: crate::features::ComposeTools,
}

impl Popups {
    fn swap(&mut self, app: &mut RustCord) {
        use std::mem::swap;
        super::motion::swap_window(&mut self.motion);
        super::press::swap_window(&mut self.press);
        swap(&mut self.voice, &mut app.voice_ui.menu);
        swap(&mut self.member, &mut app.moderation.menu);
        swap(&mut self.dialog, &mut app.moderation.dialog);
        swap(&mut self.menu_drawn, &mut app.voice_ui.menu_drawn);
        swap(&mut self.board, &mut app.soundboard.open);
        swap(&mut self.share, &mut app.share_picker);
        swap(&mut self.invite, &mut app.invite);
        swap(&mut self.hide_video, &mut app.voice_ui.hide_own_video_alert);
        swap(&mut self.profile, &mut app.profile);
        swap(&mut self.profile_more, &mut app.profile_more);
        swap(&mut self.full_profile, &mut app.full_profile);
        swap(&mut self.message, &mut app.context_menu);
        swap(&mut self.emoji, &mut app.emoji_picker);
        swap(&mut self.gif, &mut app.gif_picker);
        swap(&mut self.reply, &mut app.reply);
        swap(&mut self.editing, &mut app.editing);
        // Drafts, uploads, pending requests and emoji history stay shared.
        let (a, b) = (&mut self.compose, &mut app.compose);
        swap(&mut a.plus_menu, &mut b.plus_menu);
        swap(&mut a.upload_edit, &mut b.upload_edit);
        swap(&mut a.remove_attachment, &mut b.remove_attachment);
        swap(&mut a.schedule_dialog, &mut b.schedule_dialog);
        swap(&mut a.too_long, &mut b.too_long);
        swap(&mut a.text_menu, &mut b.text_menu);
        swap(&mut a.text_menu_word, &mut b.text_menu_word);
        swap(&mut a.text_menu_touch, &mut b.text_menu_touch);
        swap(&mut a.text_hold, &mut b.text_hold);
        swap(&mut a.expression, &mut b.expression);
        swap(&mut a.expression_buttons, &mut b.expression_buttons);
        swap(&mut a.composer_rect, &mut b.composer_rect);
        swap(&mut a.composer_owner, &mut b.composer_owner);
        swap(&mut a.mention, &mut b.mention);
        swap(&mut a.mention_rows, &mut b.mention_rows);
        swap(&mut a.mention_sel, &mut b.mention_sel);
        swap(&mut a.focus_composer, &mut b.focus_composer);
        swap(&mut a.paste_key, &mut b.paste_key);
        swap(&mut a.ime_channel, &mut b.ime_channel);
        swap(&mut a.blurred, &mut b.blurred);
        swap(&mut a.mention_dismissed, &mut b.mention_dismissed);
        swap(&mut a.mention_pick, &mut b.mention_pick);
        swap(&mut a.mention_nav, &mut b.mention_nav);
        swap(&mut a.apps_dismissed, &mut b.apps_dismissed);
        swap(&mut a.apps_pick, &mut b.apps_pick);
        swap(&mut a.apps_nav, &mut b.apps_nav);
        swap(&mut a.apps_listing, &mut b.apps_listing);
        swap(&mut a.apps_sel, &mut b.apps_sel);
        swap(&mut a.command_picker, &mut b.command_picker);
    }
}

impl RustCord {
    /// The chat beneath a menu, independent of navigation in the other window.
    pub(crate) fn viewport_channel(&self) -> Option<Id> {
        if self.ctx.viewport_id() == viewport() {
            self.voice.as_ref().map(|v| v.channel)
        } else {
            self.current_channel
        }
    }

    pub(crate) fn set_call_fullscreen(&self, on: bool) {
        // A stream can end in the root's event pump, outside the call pass.
        let target = if self.call_popout.is_some() { viewport() } else { self.ctx.viewport_id() };
        self.ctx.send_viewport_cmd_to(target, egui::ViewportCommand::Fullscreen(on));
    }

    pub(crate) fn open_call_popout(&mut self, channel: Id) {
        let mut popups = Popups::default();
        if self.current_channel == Some(channel) {
            popups.reply = self.reply.take();
            popups.editing = self.editing.take();
        }
        self.call_popout = Some(Box::new(CallPopout { channel, initial: self.prefs.call_window, popups }));
        self.ctx.request_repaint_of(ViewportId::ROOT);
    }

    pub(crate) fn close_call_popout(&mut self) {
        if let Some(window) = self.call_popout.take() {
            self.ctx.data_mut(|d| {
                d.remove::<bool>(egui::Id::new(("call_stream_volume_open", viewport())));
                d.remove::<f64>(egui::Id::new(("call_controls_active", viewport())));
            });
            if self.current_channel == Some(window.channel) {
                self.reply = window.popups.reply;
                self.editing = window.popups.editing;
            }
            self.camera.fullscreen = false;
            for watch in &mut self.watching {
                watch.fullscreen = false;
            }
            if window.initial != self.prefs.call_window {
                crate::features::save_prefs(self.config_dir.as_deref(), &self.prefs);
            }
            self.ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    pub(super) fn call_placeholder(&mut self, ui: &mut Ui, full: Rect) {
        let center = full.center();
        ui.painter().text(center - vec2(0.0, 52.0), Align2::CENTER_CENTER, icon::WINDOW_LAUNCH, icon_font(36.0), Color32::from_gray(165));
        ui.painter().text(center, Align2::CENTER_CENTER, crate::i18n::tr("This call is in its own window."), crate::style::medium(16.0), Color32::WHITE);
        let button = super::button::Button::primary("Pop In");
        let rect = Rect::from_center_size(center + vec2(0.0, 48.0), vec2(button.measure(ui), super::button::Size::Md.height()));
        if button.show_at(ui, &self.theme, rect, egui::Id::new("call_pop_in")).clicked() {
            self.close_call_popout();
        }
    }

    pub(crate) fn call_popout_ui(&mut self, ctx: &Context, paste: bool) {
        let Some(mut window) = self.call_popout.take() else { return };
        let channel = window.channel;
        let active = self.screen == Screen::Main && self.voice.as_ref().is_some_and(|v| v.channel == channel && v.guild.is_some());
        let mut keep = false;
        if active {
            let name = self.store.channels.get(&channel).and_then(|c| c.name.as_deref()).unwrap_or_default();
            let mut builder = egui::ViewportBuilder::default().with_title(format!("{name} - RustCord")).with_decorations(true)
                .with_min_inner_size([640.0, 360.0]).with_inner_size([960.0, 600.0]);
            if let Some([x, y, w, h]) = window.initial {
                builder = builder.with_position([x, y]).with_inner_size([w, h]);
            }
            ctx.show_viewport_immediate(viewport(), builder, |ctx, class| {
                if class != egui::ViewportClass::Immediate || ctx.input(|i| i.viewport().close_requested()) {
                    return;
                }
                keep = true;
                if let Some(place) = ctx.input(|i| placement(i.viewport())) {
                    self.prefs.call_window = Some(place);
                }
                let animating = super::animating();
                super::set_animating(ctx.input(|i| i.focused));
                window.popups.swap(self);
                self.compose.paste_key = paste && ctx.input(|i| i.focused);
                self.compose.composer_rect = None;
                if !self.camera.fullscreen && !self.watching.iter().any(|w| w.fullscreen) {
                    egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| self.call_view_ui(ui, channel));
                }
                self.watching_fullscreen_ui(ctx);
                self.camera_fullscreen_ui(ctx);
                self.voice_menu_ui(ctx);
                self.moderation_ui(ctx);
                self.soundboard_ui(ctx);
                self.hide_own_video_alert_ui(ctx);
                self.stage_dialogs_ui(ctx);
                self.camera_confirm_ui(ctx);
                self.context_menu_ui(ctx);
                self.attachment_dialogs_ui(ctx);
                self.plus_menu_ui(ctx);
                self.message_too_long_ui(ctx);
                self.schedule_dialog_ui(ctx);
                if self.compose.poll.as_ref().is_some_and(|d| d.channel == channel) {
                    self.poll_dialog_ui(ctx);
                }
                self.expression_picker_ui(ctx);
                self.app_launcher_ui(ctx);
                self.mention_list_ui(ctx);
                self.emoji_picker_ui(ctx);
                self.picker_favorites_menu_ui(ctx);
                self.profile_ui(ctx);
                self.full_profile_ui(ctx);
                self.profile_more_ui(ctx);
                self.share_picker_ui(ctx);
                if self.invite.is_some() {
                    self.invite_modal_ui(ctx);
                }
                super::press::end_frame(ctx);
                super::motion::end_frame(ctx);
                window.popups.swap(self);
                super::set_animating(animating);
            });
        }
        self.call_popout = Some(window);
        if !keep || self.voice.as_ref().is_none_or(|v| v.channel != channel) {
            self.close_call_popout();
        }
    }
}

/// Only the normal size belongs in preferences. A minimized window can be
/// a tiny rectangle far outside the desktop on Windows.
fn placement(info: &egui::ViewportInfo) -> Option<[f32; 4]> {
    if info.minimized == Some(true) || info.maximized == Some(true) || info.fullscreen == Some(true) {
        return None;
    }
    let pos = info.outer_rect?.min;
    let size = info.inner_rect?.size();
    (size.x >= 640.0 && size.y >= 360.0).then_some([pos.x, pos.y, size.x, size.y])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_frame_origin_and_client_size_on_a_left_display() {
        let info = egui::ViewportInfo {
            outer_rect: Some(Rect::from_min_size(egui::pos2(-1700.0, 12.0), vec2(976.0, 640.0))),
            inner_rect: Some(Rect::from_min_size(egui::pos2(-1692.0, 44.0), vec2(960.0, 600.0))),
            ..Default::default()
        };
        let place = placement(&info);
        assert_eq!(place, Some([-1700.0, 12.0, 960.0, 600.0]));
        let mut prefs: crate::features::LocalPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.call_window, None);
        prefs.call_window = place;
        let saved = serde_json::to_string(&prefs).unwrap();
        assert_eq!(serde_json::from_str::<crate::features::LocalPrefs>(&saved).unwrap().call_window, place);
    }

    #[test]
    fn temporary_window_states_never_replace_the_restored_position() {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let info = egui::ViewportInfo { outer_rect: Some(rect), inner_rect: Some(rect), ..Default::default() };
        assert_eq!(placement(&egui::ViewportInfo { minimized: Some(true), ..info.clone() }), None);
        assert_eq!(placement(&egui::ViewportInfo { maximized: Some(true), ..info.clone() }), None);
        assert_eq!(placement(&egui::ViewportInfo { fullscreen: Some(true), ..info.clone() }), None);
        let sliver = Rect::from_min_size(egui::pos2(-32000.0, -32000.0), vec2(160.0, 28.0));
        assert_eq!(placement(&egui::ViewportInfo { inner_rect: Some(sliver), ..info }), None);
    }
}
