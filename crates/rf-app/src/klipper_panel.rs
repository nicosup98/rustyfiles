//! Clipboard history panel backed by KDE Plasma's Klipper over D-Bus (`rf_win::klipper`).
//!
//! Opens as a single-instance floating window via `rustyfiles --clipboard` so users can bind
//! a KDE shortcut (e.g. `Meta+V`) to it without replacing Klipper.

pub const LAUNCH_ARG: &str = "--clipboard";

#[cfg(target_os = "linux")]
mod imp {
    use gpui::{
        AnyWindowHandle, App, AppContext, Context, Focusable, Global, InteractiveElement,
        IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window,
        WindowBounds, div, px, size,
    };
    use rf_core::cliphist::{Kept, Limits, Store};

    use crate::t;
    use crate::theme::Palette;

    struct OpenWindow(Option<AnyWindowHandle>);
    impl Global for OpenWindow {}

    pub struct KlipperPanel {
        store: Store,
        loading: bool,
        error: Option<String>,
        copied_id: Option<u64>,
        focus: gpui::FocusHandle,
    }

    impl Focusable for KlipperPanel {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus.clone()
        }
    }

    impl KlipperPanel {
        fn new(cx: &mut Context<Self>) -> Self {
            let panel = Self {
                store: Store::new(Limits::default()),
                loading: true,
                error: None,
                copied_id: None,
                focus: cx.focus_handle(),
            };
            panel.refresh(cx);
            // Refresh live when Klipper emits `clipboardHistoryUpdated` on D-Bus.
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
            rf_win::klipper::watch(move || {
                let _ = tx.unbounded_send(());
            });
            cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                while rx.next().await.is_some() {
                    if this.update(cx, |v, cx| v.refresh(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            panel
        }

        fn refresh(&self, cx: &mut Context<Self>) {
            let task = cx.background_spawn(async {
                if !rf_win::klipper::is_available() {
                    return Err("Klipper is not running on D-Bus (org.kde.klipper)".to_string());
                }
                rf_win::klipper::fetch_entries(50).map_err(|e| e.to_string())
            });
            cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |v, cx| {
                    v.loading = false;
                    match res {
                        Ok(entries) => {
                            v.error = None;
                            v.store.clear(false);
                            rf_win::klipper::merge_into_store(&mut v.store, entries, 0);
                        }
                        Err(e) => {
                            v.error = Some(e);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        fn copy_entry(&mut self, id: u64, text: String, window: &mut Window, cx: &mut Context<Self>) {
            self.copied_id = Some(id);
            cx.notify();
            let task = cx.background_spawn(async move {
                let _ = rf_win::klipper::set_contents(&text);
            });
            cx.spawn_in(window, async move |_, cx| {
                task.await;
                let _ = cx.update(|window, _| {
                    window.remove_window();
                });
            })
            .detach();
        }

        fn clear_all(&mut self, cx: &mut Context<Self>) {
            self.store.clear(false);
            self.copied_id = None;
            cx.notify();
            let task = cx.background_spawn(async {
                let _ = rf_win::klipper::clear_history();
            });
            cx.spawn(async move |this, cx| {
                task.await;
                let _ = this.update(cx, |v, cx| {
                    v.refresh(cx);
                });
            })
            .detach();
        }
    }

    impl Render for KlipperPanel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let entries: Vec<(u64, String)> = self
                .store
                .entries()
                .filter_map(|e| match &e.kept {
                    Kept::Text(s) => Some((e.id, s.clone())),
                    _ => None,
                })
                .collect();

            let header = div()
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(p.border)
                .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).text_color(p.text).child(t!("Pano")))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("klipper-refresh")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.loading = true;
                                    v.refresh(cx);
                                    cx.notify();
                                }))
                                .child(t!("Yenile")),
                        )
                        .child(
                            div()
                                .id("klipper-clear")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .on_click(cx.listener(|v, _, _, cx| v.clear_all(cx)))
                                .child(t!("Temizle")),
                        ),
                );

            let body = if let Some(err) = &self.error {
                div().p_4().text_sm().text_color(p.text_secondary).child(err.clone()).into_any_element()
            } else if self.loading && entries.is_empty() {
                div().p_4().text_sm().text_color(p.text_secondary).child("...").into_any_element()
            } else if entries.is_empty() {
                div().p_4().text_sm().text_color(p.text_secondary).child(t!("Boş")).into_any_element()
            } else {
                div()
                    .id("klipper-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .gap_1()
                    .children(entries.into_iter().map(|(id, text)| {
                        let preview = {
                            let one_line = text.replace(['\r', '\n'], " ");
                            if one_line.chars().count() > 160 {
                                let cut: String = one_line.chars().take(160).collect();
                                format!("{cut}…")
                            } else {
                                one_line
                            }
                        };
                        let is_copied = self.copied_id == Some(id);
                        let copy_text = text.clone();
                        div()
                            .id(("klipper-item", id))
                            .w_full()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if is_copied { p.accent } else { p.border })
                            .bg(p.tile_bg)
                            .text_sm()
                            .text_color(p.text)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.tile_hover))
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.copy_entry(id, copy_text.clone(), window, cx);
                            }))
                            .child(preview)
                    }))
                    .into_any_element()
            };

            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(p.card_bg)
                .text_color(p.text)
                .track_focus(&self.focus)
                .child(header)
                .child(body)
        }
    }

    pub fn open_window(cx: &mut App) {
        if let Some(h) = cx.try_global::<OpenWindow>().and_then(|w| w.0)
            && h.update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
        let bounds = WindowBounds::centered(None, size(px(480.), px(540.)), cx);
        let options = gpui::WindowOptions {
            window_bounds: Some(bounds),
            window_min_size: Some(size(px(360.), px(320.))),
            ..rf_ui::title_bar::window_options()
        };
        static OPENING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if OPENING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let opened = cx.open_window(options, |window, cx| {
            window.set_window_title("RustyFiles — Clipboard");
            cx.new(KlipperPanel::new)
        });
        cx.spawn(async move |cx| {
            let result = opened.await;
            OPENING.store(false, std::sync::atomic::Ordering::Release);
            if let Ok(h) = result {
                let _ = cx.update(|cx| cx.set_global(OpenWindow(Some(*h))));
            }
        })
        .detach();
    }
}

#[cfg(target_os = "linux")]
pub use imp::open_window;

#[cfg(not(target_os = "linux"))]
pub fn open_window(_cx: &mut gpui::App) {}
