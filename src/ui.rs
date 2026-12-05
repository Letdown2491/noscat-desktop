//! Shared building blocks, so every page speaks the same visual language:
//! the type scale (page title 18 semibold, section label 12 semibold muted,
//! body 14 with names medium, details 12), cards and their rows, empty
//! states, and the logo.

use std::sync::{Arc, LazyLock};

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::gpui::prelude::FluentBuilder as _;
use gpui_kit::gpui::{
    div, img, px, AnyElement, App, Div, FontWeight, Hsla, Image, ImageFormat, IntoElement,
    ParentElement as _, SharedString, Styled as _,
};
use noscat_client::ServiceAccess;
use gpui_kit_assets::IconName;

/// The Noscat mark (the cat in its mesh) in a circle, as the apps show
/// it. `noscat.svg`, the launcher icon, is the same art in a rounded
/// square.
static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(ImageFormat::Svg, include_bytes!("../assets/noscat-round.svg").to_vec()))
});

pub fn logo(size: f32) -> impl IntoElement {
    img(LOGO.clone()).size(px(size)).flex_shrink_0()
}

/// A page's title.
pub fn page_title(text: impl Into<SharedString>) -> Label {
    Label::new(text).text_size(px(18.)).font_weight(FontWeight::SEMIBOLD)
}

/// A section's label: small, semibold, muted, so sections are scannable
/// without competing with the content.
pub fn section_label(text: impl Into<SharedString>, muted: Hsla) -> Label {
    Label::new(text)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(muted)
}

/// A name in a list (device, conversation, file): medium weight.
pub fn name(text: impl Into<SharedString>) -> Label {
    Label::new(text).font_weight(FontWeight::MEDIUM)
}

/// The empty state every list uses: icon, title, one line, and optionally
/// the action that fills it.
pub fn empty_state(
    icon: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    muted: Hsla,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .py_16()
        .px_4()
        .child(Icon::new(icon).with_size(px(28.)).text_color(muted))
        .child(Label::new(title).font_weight(FontWeight::MEDIUM))
        .child(Label::new(hint).text_sm().text_color(muted))
}

/// A card's frame: rounded and bordered, on `surface` if given. Join's
/// steps fill it themselves; [`card`] fills it with rows.
pub fn card_frame(border: Hsla, surface: Option<Hsla>) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .border_1()
        .border_color(border)
        .when_some(surface, |d, s| d.bg(s))
}

/// A card of rows with a hairline between each two (Settings, Services).
pub fn card(rows: impl IntoIterator<Item = AnyElement>, border: Hsla, surface: Option<Hsla>) -> Div {
    let mut card = card_frame(border, surface).overflow_hidden();
    for (i, r) in rows.into_iter().enumerate() {
        card = card.child(div().when(i > 0, |d| d.border_t_1().border_color(border)).child(r));
    }
    card
}

/// A card's row: an optional leading element (an icon), a title over an
/// optional detail line, then the row's control or actions on the right.
pub fn row(lead: Option<AnyElement>, title: Label, detail: Option<Label>, trailing: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .children(lead)
        .child(div().flex().flex_col().gap(px(2.)).flex_1().min_w_0().child(title).children(detail))
        .child(div().flex_shrink_0().child(trailing))
}

/// A device's initial on its own colour, `size` across.
pub fn initial_circle(id: &str, name: &str, size: f32) -> Div {
    let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into());
    div()
        .flex_shrink_0()
        .rounded_full()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .bg(crate::palette::avatar(id))
        .child(Label::new(initial).text_color(crate::palette::on_color()))
}

/// Who may use a service: everyone, chosen devices or nobody as one
/// segmented control, and with chosen devices a toggle per device
/// (`devices`: npub and name). Access saves each choice at once and the
/// add form only edits itself, so each passes what a choice does:
/// `on_rule` when another of the three is picked (chosen starts with
/// nobody), `on_device` with a device and whether it is now chosen.
pub fn service_access_picker(
    id: &str,
    current: &ServiceAccess,
    devices: &[(String, String)],
    chosen_first: bool,
    border: Hsla,
    on_rule: impl Fn(ServiceAccess, &mut App) + 'static,
    on_device: impl Fn(String, bool, &mut App) + 'static,
) -> (Div, Option<Div>) {
    let on_rule = Rc::new(on_rule);
    let pick = |label: &'static str, to: ServiceAccess| {
        let on = std::mem::discriminant(current) == std::mem::discriminant(&to);
        let on_rule = on_rule.clone();
        Button::new(SharedString::from(format!("{id}-rule-{label}")))
            .label(label)
            .compact()
            .ghost()
            .selected(on)
            .on_click(move |_, _, cx| {
                if !on {
                    on_rule(to.clone(), cx);
                }
            })
    };
    let (everyone, chosen, nobody) =
        (pick("Everyone", ServiceAccess::Everyone), pick("Chosen devices", ServiceAccess::Chosen(Vec::new())), pick("Nobody", ServiceAccess::Nobody));
    let segments = div().flex().flex_row().p(px(2.)).gap(px(2.)).rounded(px(6.)).border_1().border_color(border);
    let segments = if chosen_first {
        segments.child(chosen).child(everyone).child(nobody)
    } else {
        segments.child(everyone).child(chosen).child(nobody)
    };
    let ServiceAccess::Chosen(picked) = current else { return (segments, None) };
    let on_device = Rc::new(on_device);
    let mut chips = div().flex().flex_row().flex_wrap().gap_1();
    for (npub, name) in devices {
        let on = picked.contains(npub);
        let (npub, on_device) = (npub.clone(), on_device.clone());
        chips = chips.child(
            Button::new(SharedString::from(format!("{id}-choose-{npub}")))
                .label(name.clone())
                .icon(if on { IconName::Check } else { IconName::Plus })
                .compact()
                .ghost()
                .selected(on)
                .on_click(move |_, _, cx| on_device(npub.clone(), !on, cx)),
        );
    }
    (segments, Some(chips))
}
