//! Chat tab, the desktop messenger shape: the conversation list on the
//! left, the open conversation on the right (optimistic bubbles and an
//! input row). Files dropped on the conversation are sent to that device.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    div, list, px, AnyElement, App, AppContext as _, Context, Entity, ExternalPaths, FollowMode,
    FontWeight, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui_kit_assets::IconName;

use crate::palette;
use crate::state::{MessageState, Presence, Session};
use crate::views::devices::avatar;

/// Consecutive messages from one sender this close together form a group.
const GROUP_WINDOW_MS: u64 = 5 * 60 * 1000;

/// A day divider: "Today", "Yesterday", then "Mon, Nov 23" (with the
/// year once it is not this year's).
fn day_label(day: jiff::civil::Date) -> String {
    let today = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system()).date();
    if day == today {
        "Today".into()
    } else if today.yesterday().ok() == Some(day) {
        "Yesterday".into()
    } else if day.year() == today.year() {
        day.strftime("%a, %b %-d").to_string()
    } else {
        day.strftime("%a, %b %-d, %Y").to_string()
    }
}

pub struct ChatView {
    session: Entity<Session>,
    input: Entity<InputState>,
    /// The open conversation's messages, laid out only where they show:
    /// a long history costs what fits on screen. It follows the end while
    /// the user is there, and stays put when they scrolled up to read.
    list: ListState,
    /// The conversation last rendered and each item's fingerprint, so the
    /// list re-measures only the items that changed.
    rendered: Option<(String, Vec<u64>)>,
}

/// One message as the list shows it, with what goes before it.
#[derive(Debug, Clone, Hash)]
struct Item {
    /// Its index in the conversation (delete and retry use it).
    index: usize,
    text: String,
    outbound: bool,
    failed: bool,
    /// Time and delivery ("12:30 · delivered").
    meta: String,
    /// A day divider above it, for the first message of a day.
    day: Option<String>,
    /// Close to the one before from the same sender: less space above.
    grouped: bool,
}

impl Item {
    fn print(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// The list items for a conversation: day dividers, groups of messages
/// from one sender within a few minutes, and "delivered" on the newest
/// delivered message only (older ones are implied, as in every messenger).
fn items(messages: &[crate::state::ChatMessage]) -> Vec<Item> {
    let last_delivered = messages.iter().rposition(|m| m.outbound && m.state == MessageState::Delivered);
    let mut prev: Option<(bool, u64, jiff::civil::Date)> = None;
    let mut out = Vec::with_capacity(messages.len());
    for (index, m) in messages.iter().enumerate() {
        let day = crate::timefmt::local_date(m.at_ms);
        let new_day = prev.is_none_or(|(_, _, d)| Some(d) != day);
        let grouped = !new_day
            && prev.is_some_and(|(outbound, at, _)| outbound == m.outbound && m.at_ms.saturating_sub(at) < GROUP_WINDOW_MS);
        prev = day.map(|d| (m.outbound, m.at_ms, d));
        let time = crate::timefmt::clock(m.at_ms);
        let meta = match m.state {
            MessageState::Sending => format!("{time} · sending"),
            MessageState::Delivered if Some(index) == last_delivered => format!("{time} · delivered"),
            MessageState::Failed if m.outbound => format!("{time} · not delivered"),
            _ => time,
        };
        out.push(Item {
            index,
            text: m.text.clone(),
            outbound: m.outbound,
            failed: m.outbound && m.state == MessageState::Failed,
            meta,
            day: if new_day { day.map(day_label) } else { None },
            grouped,
        });
    }
    out
}

/// What changed between two renders, as a splice: the range of old items
/// replaced and how many new ones take their place. `None`: nothing.
fn splice_of(old: &[u64], new: &[u64]) -> Option<(std::ops::Range<usize>, usize)> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if head == old.len() && head == new.len() {
        return None;
    }
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    Some((head..old.len() - tail, new.len() - head - tail))
}

/// One message: its day divider, the bubble (with Delete beside it on
/// hover) and, when it failed, Try again and Delete under it.
fn message_item(item: &Item, last: bool, peer: &str, session: &Entity<Session>, cx: &mut App) -> AnyElement {
    let theme = cx.theme().clone();
    let index = item.index;
    let (bg, fg) = if item.outbound {
        (palette::blue(), palette::on_color())
    } else {
        (theme.secondary, theme.secondary_foreground)
    };
    let meta_color = if item.failed { palette::danger_on_blue() } else { fg.opacity(0.7) };
    let bubble = div()
        .max_w_3_4()
        .px_3()
        .py_2()
        .rounded(px(12.))
        .bg(bg)
        .text_color(fg)
        .when(item.failed, |b| b.border_1().border_color(palette::danger()))
        .child(
            div()
                .flex()
                .flex_col()
                .child(Label::new(item.text.clone()).text_color(fg))
                .child(Label::new(item.meta.clone()).text_xs().text_color(meta_color)),
        );
    let delete_here = {
        let (peer, session) = (peer.to_string(), session.clone());
        move |cx: &mut App| session.update(cx, |s, cx| s.delete_chat(&peer, index, cx))
    };
    // Delete: a small icon beside the bubble on hover, so it takes no
    // space until wanted.
    let group = SharedString::from(format!("message-{index}"));
    let delete = div().invisible().group_hover(group.clone(), |s| s.visible()).flex_shrink_0().child(
        Button::new(SharedString::from(format!("delete-{index}")))
            .icon(IconName::Trash)
            .ghost()
            .xsmall()
            .tooltip("Delete from this computer")
            .on_click({
                let delete_here = delete_here.clone();
                move |_, _, cx| delete_here(cx)
            }),
    );
    let line = div().w_full().flex().flex_row().items_center().gap_1().px_4().group(group);
    let line = if item.outbound {
        line.child(div().flex_1()).child(delete).child(bubble)
    } else {
        line.child(bubble).child(delete).child(div().flex_1())
    };
    let divider = item.day.clone().map(|day| {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_4()
            .pt_4()
            .pb_1()
            .child(div().flex_1().h(px(1.)).bg(theme.border))
            .child(Label::new(day).text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground))
            .child(div().flex_1().h(px(1.)).bg(theme.border))
    });
    // A failed message keeps its way out in view: Try again, Delete.
    let way_out = item.failed.then(|| {
        let link = |id: String, label: &'static str| {
            div()
                .id(SharedString::from(id))
                .text_xs()
                .text_color(theme.muted_foreground)
                .cursor_pointer()
                .hover(|s| s.text_color(theme.foreground))
                .child(label)
        };
        let retry = {
            let (peer, session) = (peer.to_string(), session.clone());
            move |_: &_, _: &mut Window, cx: &mut App| session.update(cx, |s, cx| s.retry_chat(&peer, index, cx))
        };
        div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_3()
            .px_4()
            .pt_1()
            .child(link(format!("retry-{index}"), "Try again").on_click(retry))
            .child(link(format!("delete-failed-{index}"), "Delete").on_click(move |_, _, cx| delete_here(cx)))
    });
    // The full width: a list lays each item out on its own, and one sized
    // to its content would squeeze the bubbles and misplace the sent ones.
    div()
        .w_full()
        .flex()
        .flex_col()
        .children(divider)
        .child(div().mt(px(if item.grouped { 2. } else { 10. })).child(line))
        .children(way_out)
        .when(last, |d| d.pb_4())
        .into_any_element()
}

impl ChatView {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Message"));
        // Enter sends, like every desktop chat client. The peer is read at
        // send time so the subscription works for any open conversation.
        cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let peer = this.session.read(cx).active_chat.clone();
                if let Some(peer) = peer {
                    this.send(&peer, window, cx);
                }
            }
        })
        .detach();
        Self {
            session,
            input,
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            rendered: None,
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = self.session.read(cx).active_chat.clone();
        let list = self.render_conversations(active.as_deref(), cx);
        let right = match active {
            Some(peer) => self.render_conversation(&peer, cx),
            None => {
                self.rendered = None;
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::MessageSquare)
                            .with_size(px(28.))
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        Label::new("Pick a conversation")
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_row()
            .size_full()
            .child(
                div()
                    .w(px(280.))
                    .flex_shrink_0()
                    .h_full()
                    .border_r_1()
                    .border_color(theme.border)
                    .child(list),
            )
            .child(div().flex_1().min_w_0().h_full().child(right))
    }
}

impl ChatView {
    /// The conversation list: one row per member we have (or can start) a
    /// chat with, the open one highlighted.
    fn render_conversations(&self, active: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let theme = cx.theme().clone();

        // Every member is listed (a message can arrive later), latest
        // conversation first, then the rest in device order. Our own
        // device is in the roster but is nobody's chat partner.
        let my_npub = session.my_npub.clone();
        let mut peers: Vec<String> = session.conversations.keys().cloned().collect();
        for device in &session.roster {
            peers.push(device.npub.clone());
        }
        peers.retain(|peer| Some(peer) != my_npub.as_ref());
        peers.sort();
        peers.dedup();
        let last_at = |peer: &String| session.conversations.get(peer).and_then(|m| m.last()).map_or(0, |m| m.at_ms);
        let rank = |peer: &String| session.roster.iter().position(|d| &d.npub == peer).unwrap_or(usize::MAX);
        peers.sort_by(|a, b| last_at(b).cmp(&last_at(a)).then_with(|| rank(a).cmp(&rank(b))).then_with(|| a.cmp(b)));

        let mut list = div()
            .id("chat-list")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll();

        if peers.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .child(
                        Label::new("No other devices in the mesh yet.")
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    ),
            );
        }

        let rows: Vec<_> = peers
            .into_iter()
            .map(|peer| {
                let device = session.roster.iter().find(|d| d.npub == peer);
                let name = device.map(|d| d.display_name()).unwrap_or_else(|| "device".to_string());
                let dot = device.map(|d| session.presence_of(d).0).unwrap_or(Presence::Offline);
                let last = session
                    .conversations
                    .get(&peer)
                    .and_then(|m| m.last())
                    .map(|m| (m.text.clone(), m.at_ms, m.outbound));
                let unread = session.unread.get(&peer).copied().unwrap_or(0);
                (peer, name, dot, last, unread)
            })
            .collect();

        for (peer, name, dot, last, unread) in rows {
            let selected = active == Some(peer.as_str());
            let preview = match &last {
                Some((text, _, true)) => format!("You: {text}"),
                Some((text, _, false)) => text.clone(),
                None => "No messages yet".to_string(),
            };
            let row = div()
                .id(SharedString::from(format!("conversation-row-{peer}")))
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_3()
                .py_2p5()
                .mx_2()
                .my_0p5()
                .rounded(px(8.))
                .cursor_pointer()
                .when(selected, |s| s.bg(theme.accent))
                .when(!selected, |s| s.hover(|s| s.bg(theme.secondary)))
                .on_click(cx.listener({
                    let peer = peer.clone();
                    move |this, _, window, cx| {
                        this.session.update(cx, |s, cx| {
                            s.active_chat = Some(peer.clone());
                            s.open_conversation(&peer, cx);
                        });
                        this.input.update(cx, |i, cx| i.focus(window, cx));
                    }
                }))
                .child(avatar(&peer, &name, dot, theme.background))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .child(crate::ui::name(name).truncate())
                        .child(
                            Label::new(preview)
                                .text_sm()
                                .truncate()
                                .text_color(theme.muted_foreground),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap_1()
                        .flex_shrink_0()
                        .children(last.as_ref().map(|(_, at_ms, _)| {
                            Label::new(crate::timefmt::clock_or_day(*at_ms))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                        }))
                        .children((unread > 0).then(|| {
                            div()
                                .rounded_full()
                                .px_1p5()
                                .min_w(px(18.))
                                .text_center()
                                .bg(palette::blue())
                                .child(
                                    Label::new(unread.to_string())
                                        .text_xs()
                                        .text_color(palette::on_color()),
                                )
                        })),
                );
            list = list.child(row);
        }

        list.into_any_element()
    }

    /// The open conversation: header, bubbles, input row. Dropping files
    /// anywhere on it sends them to this device.
    fn render_conversation(&mut self, peer: &str, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let theme = cx.theme().clone();
        let messages = session.conversations.get(peer).cloned().unwrap_or_default();
        let device = session.roster.iter().find(|d| d.npub == peer);
        let name = device.map(|d| d.display_name()).unwrap_or_else(|| "device".to_string());
        let (dot, presence) = device
            .map(|d| session.presence_of(d))
            .unwrap_or((Presence::Offline, String::new()));
        let send_status = crate::views::send_status::send_status(session, peer, theme.muted_foreground);

        // A newly opened conversation starts at its end; a change splices
        // in only the items it touched. Sending scrolls to the end even
        // when the user had scrolled up.
        let items = items(&messages);
        let prints: Vec<u64> = items.iter().map(Item::print).collect();
        match self.rendered.take() {
            Some((p, old)) if p == peer => {
                if let Some((range, count)) = splice_of(&old, &prints) {
                    self.list.splice(range, count);
                    if prints.len() > old.len() && items.last().is_some_and(|i| i.outbound) {
                        self.list.scroll_to_end();
                    }
                }
            }
            _ => {
                self.list.reset(prints.len());
                self.list.set_follow_mode(FollowMode::Tail);
            }
        }
        self.rendered = Some((peer.to_string(), prints));

        let bubbles = if messages.is_empty() {
            div().flex_1().min_h_0().flex().items_center().justify_center().child(
                Label::new(format!("Say hi to {name}, or drop a file here to send it."))
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
        } else {
            let items = std::rc::Rc::new(items);
            let (session, peer) = (self.session.clone(), peer.to_string());
            div().flex_1().min_h_0().child(
                list(self.list.clone(), move |ix, _, cx| match items.get(ix) {
                    Some(item) => message_item(item, ix + 1 == items.len(), &peer, &session, cx),
                    None => div().into_any_element(),
                })
                .size_full(),
            )
        };

        // An offline member cannot take a message now; say so before the
        // user finds out from a failed bubble.
        let offline_note = (dot == Presence::Offline).then(|| {
            div()
                .px_4()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    Label::new(format!("{name} is offline. Messages sent now will not be delivered."))
                        .text_xs()
                        .text_color(theme.muted_foreground),
                )
        });

        let input_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                Button::new("attach")
                    .icon(IconName::Paperclip)
                    .ghost()
                    .compact()
                    .tooltip("Send a file")
                    .on_click(cx.listener({
                        let peer = peer.to_string();
                        move |this, _, _, cx| this.pick_and_send_file(&peer, cx)
                    })),
            )
            .child(div().flex_1().child(Input::new(&self.input)))
            .child(
                Button::new("send")
                    .icon(IconName::Send)
                    .primary()
                    .compact()
                    .tooltip("Send (Enter)")
                    .on_click(cx.listener({
                        let peer = peer.to_string();
                        move |this, _, window, cx| this.send(&peer, window, cx)
                    })),
            );

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(avatar(peer, &name, dot, theme.background))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(crate::ui::name(name).truncate())
                    .child(Label::new(presence).text_xs().text_color(theme.muted_foreground)),
            );

        div()
            .id("conversation")
            .flex()
            .flex_col()
            .size_full()
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(theme.accent.opacity(0.35)))
            .on_drop(cx.listener({
                let peer = peer.to_string();
                move |this, paths: &ExternalPaths, _, cx| {
                    for path in paths.paths().iter().filter(|p| p.is_file()) {
                        let path = path.clone();
                        this.session.update(cx, |s, cx| s.send_file(&peer, path, cx));
                    }
                }
            }))
            .child(header)
            .child(bubbles)
            .children(offline_note)
            // Files sent from here (dropped or attached): progress above
            // the input, where the user is looking.
            .children(send_status.map(|s| div().px_4().pt_2().child(s)))
            .child(input_row)
            .into_any_element()
    }

    fn send(&mut self, peer: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.session.update(cx, |s, cx| s.send_chat(peer, &text, cx));
        self.input.update(cx, |i, cx| {
            i.set_value("", window, cx);
        });
        cx.notify();
    }

    /// Open the portal file picker in the background and start the transfer.
    fn pick_and_send_file(&mut self, peer: &str, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| s.pick_and_send_file(peer, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ChatMessage;

    #[test]
    fn splices_cover_only_what_changed() {
        assert_eq!(splice_of(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(splice_of(&[1, 2], &[1, 2, 3, 4]), Some((2..2, 2)), "appended");
        assert_eq!(splice_of(&[1, 2, 3], &[1, 3]), Some((1..2, 0)), "deleted");
        assert_eq!(splice_of(&[1, 2, 3], &[1, 9, 3]), Some((1..2, 1)), "changed in place");
        assert_eq!(splice_of(&[], &[1]), Some((0..0, 1)));
        assert_eq!(splice_of(&[1], &[]), Some((0..1, 0)));
        // A repeated value cannot make the head and tail overlap.
        assert_eq!(splice_of(&[1, 1], &[1, 1, 1]), Some((2..2, 1)));
    }

    fn message(outbound: bool, state: MessageState, at_ms: u64) -> ChatMessage {
        ChatMessage { outbound, text: "x".into(), state, at_ms }
    }

    #[test]
    fn items_group_divide_and_mark_the_newest_delivered() {
        let t = 1_750_000_000_000;
        let ms = [
            message(true, MessageState::Delivered, t),
            message(true, MessageState::Delivered, t + 60_000),
            message(false, MessageState::Sent, t + 120_000),
            message(true, MessageState::Failed, t + 3_600_000),
        ];
        let it = items(&ms);
        assert!(it[0].day.is_some() && it[1..].iter().all(|i| i.day.is_none()), "one divider for the day");
        assert_eq!(it.iter().map(|i| i.grouped).collect::<Vec<_>>(), [false, true, false, false]);
        assert!(!it[0].meta.contains("delivered") && it[1].meta.ends_with("· delivered"));
        assert!(it[3].failed && it[3].meta.ends_with("· not delivered"));
        // A state change alters only that item's fingerprint.
        let mut later = ms.clone();
        later[3].state = MessageState::Sending;
        let (a, b): (Vec<u64>, Vec<u64>) = (it.iter().map(Item::print).collect(), items(&later).iter().map(Item::print).collect());
        assert_eq!(splice_of(&a, &b), Some((3..4, 1)));
    }
}
