use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Page {
    Api,
    Video,
    Shortcuts,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Url,
    Model,
    Key,
}

impl Field {
    fn value(self, config: &mut agent::Config) -> &mut String {
        match self {
            Self::Url => &mut config.base_url,
            Self::Model => &mut config.model,
            Self::Key => &mut config.api_key,
        }
    }
}

pub(super) struct Dialog {
    page: Page,
    pub(super) focus: FocusHandle,
    scroll: [ScrollHandle; 3],
    shortcut_draft: shortcuts::Shortcuts,
    shortcut_search: String,
    search_active: bool,
    capturing: Option<String>,
    shortcut_message: Option<String>,
    draft: agent::Config,
    field: Option<Field>,
    cursor: usize,
    selected: bool,
    pub testing: bool,
    pub message: Option<Result<String, String>>,
}

impl Dialog {
    pub fn new(
        page: Page,
        shortcut_draft: shortcuts::Shortcuts,
        cx: &mut Context<TimelapseApp>,
    ) -> Self {
        let (draft, message) = match agent::Config::load() {
            Ok(config) => (config, None),
            Err(error) => {
                log::error!("读取 API 设置失败: {error:#}");
                (Default::default(), Some(Err(error.to_string())))
            }
        };
        Self {
            page,
            focus: cx.focus_handle(),
            scroll: Default::default(),
            shortcut_draft,
            shortcut_search: String::new(),
            search_active: false,
            capturing: None,
            shortcut_message: None,
            draft,
            field: None,
            cursor: 0,
            selected: false,
            testing: false,
            message,
        }
    }

    fn select(&mut self, field: Field) {
        self.field = Some(field);
        self.cursor = field.value(&mut self.draft).chars().count();
        self.selected = false;
    }

    fn input(&mut self, event: &KeyDownEvent, cx: &mut Context<TimelapseApp>) {
        let key = &event.keystroke;
        if self.page != Page::Api || self.testing {
            return;
        }
        if key.key == "tab" {
            let next = match (self.field, key.modifiers.shift) {
                (Some(Field::Url), false) | (Some(Field::Key), true) => Field::Model,
                (Some(Field::Model), false) | (Some(Field::Url), true) | (None, true) => Field::Key,
                _ => Field::Url,
            };
            self.select(next);
            cx.stop_propagation();
            return;
        }
        let Some(field) = self.field else {
            return;
        };
        let value = field.value(&mut self.draft);
        let mut chars: Vec<_> = value.chars().collect();
        if key.modifiers.control && key.key == "a" {
            self.selected = true;
            return;
        }
        match key.key.as_str() {
            "left" | "right" | "home" | "end" => {
                self.cursor = match key.key.as_str() {
                    "home" => 0,
                    "end" => chars.len(),
                    "left" if self.selected => 0,
                    "right" if self.selected => chars.len(),
                    "left" => self.cursor.saturating_sub(1),
                    _ => (self.cursor + 1).min(chars.len()),
                };
                self.selected = false;
                return;
            }
            "backspace" | "delete" => {
                if self.selected {
                    chars.clear();
                    self.cursor = 0;
                } else if key.key == "backspace" && self.cursor > 0 {
                    self.cursor -= 1;
                    chars.remove(self.cursor);
                } else if key.key == "delete" && self.cursor < chars.len() {
                    chars.remove(self.cursor);
                }
            }
            _ => {
                let text = if key.modifiers.control && key.key == "v" {
                    cx.read_from_clipboard().and_then(|item| item.text())
                } else if !key.modifiers.control && !key.modifiers.alt {
                    key.key_char.clone()
                } else {
                    None
                };
                let Some(text) = text else {
                    return;
                };
                if self.selected {
                    chars.clear();
                    self.cursor = 0;
                }
                let inserted: Vec<_> = text.chars().filter(|c| !c.is_control()).collect();
                let start = self.cursor;
                self.cursor += inserted.len();
                chars.splice(start..start, inserted);
            }
        }
        self.selected = false;
        *value = chars.into_iter().collect();
        self.message = None;
    }

    fn shortcut_input(&mut self, event: &KeyDownEvent, cx: &mut Context<TimelapseApp>) {
        let key = &event.keystroke;
        if let Some(action) = self.capturing.clone() {
            if key.key == "escape" {
                self.capturing = None;
                self.shortcut_message = Some("已取消修改".into());
            } else if let Some(binding) = shortcuts::Binding::from_key(key) {
                match self.shortcut_draft.set(&action, binding) {
                    Ok(()) => {
                        self.capturing = None;
                        self.shortcut_message = Some("已修改，请点击保存快捷键".into());
                    }
                    Err(message) => self.shortcut_message = Some(message),
                }
            } else {
                self.shortcut_message = Some("请按可用的按键组合；Esc 取消".into());
            }
            return;
        }
        if !self.search_active {
            return;
        }
        if key.modifiers.control && key.key == "a" {
            self.shortcut_search.clear();
        } else if key.modifiers.control && key.key == "v" {
            if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.shortcut_search.push_str(&value);
            }
        } else if key.key == "backspace" {
            self.shortcut_search.pop();
        } else if !key.modifiers.control && !key.modifiers.alt {
            if let Some(text) = &key.key_char {
                self.shortcut_search.push_str(text);
            }
        }
        self.shortcut_search = self
            .shortcut_search
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
    }

    fn field(
        &self,
        field: Field,
        title: &'static str,
        window: &Window,
        cx: &mut Context<TimelapseApp>,
    ) -> Div {
        let (id, value, hint) = match field {
            Field::Url => ("api-url", &self.draft.base_url, "https://example.com/v1"),
            Field::Model => ("api-model", &self.draft.model, "模型 ID"),
            Field::Key => ("api-key", &self.draft.api_key, "输入或粘贴密钥"),
        };
        let active = self.field == Some(field) && self.focus.is_focused(window);
        let selected = active && self.selected;
        let mut text = if field == Field::Key {
            "•".repeat(value.chars().count())
        } else {
            value.clone()
        };
        if active && !selected {
            let at = text
                .char_indices()
                .nth(self.cursor)
                .map_or(text.len(), |(idx, _)| idx);
            text.insert(at, '│');
        }
        let empty = text.is_empty();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(label(title, 12., TEXT_MUTED))
            .child(
                div()
                    .id(id)
                    .h(px(38.))
                    .w_full()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .px_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if active { ACCENT } else { BORDER }))
                    .bg(rgb(if selected { 0x203b5d } else { CANVAS }))
                    .cursor_text()
                    .child(
                        label(
                            if empty { hint.to_string() } else { text },
                            13.,
                            if empty { TEXT_MUTED } else { TEXT },
                        )
                        .truncate(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            if let Some(dialog) = &mut this.settings {
                                dialog.focus.focus(window);
                                if !dialog.testing {
                                    dialog.select(field);
                                }
                                cx.notify();
                            }
                        }),
                    ),
            )
    }

    fn config(&self) -> agent::Config {
        let mut draft = self.draft.clone();
        draft.base_url = draft.base_url.trim().trim_end_matches('/').to_string();
        draft.model = draft.model.trim().to_string();
        draft.api_key = draft.api_key.trim().to_string();
        draft
    }
}

impl TimelapseApp {
    pub(super) fn open_settings(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = Dialog::new(page, self.shortcuts.clone(), cx);
        dialog.focus.focus(window);
        self.settings = Some(dialog);
        cx.notify();
    }

    fn save_api(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.settings else {
            return;
        };
        match dialog.config().save() {
            Ok(()) => {
                self.status = "已保存智能体 API 设置".into();
                self.settings = None;
                self.focus_workspace(window);
            }
            Err(error) => {
                log::error!("保存 API 设置失败: {error:#}");
                dialog.message = Some(Err(error.to_string()));
            }
        }
        cx.notify();
    }

    fn test_api(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.settings else {
            return;
        };
        if dialog.testing {
            return;
        }
        let config = dialog.config().overridden();
        dialog.testing = true;
        dialog.message = None;
        self.settings_test += 1;
        let id = self.settings_test;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = config.test_connection().map_err(|e| e.to_string());
            let _ = tx.send_blocking(Msg::ApiTest(id, result));
        });
        cx.notify();
    }

    fn api_settings(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut content = children![
            label("智能体 API", 16., TEXT).font_weight(FontWeight::SEMIBOLD),
            dialog.field(Field::Url, "服务地址（含 /v1）", window, cx),
            dialog.field(Field::Model, "模型名称", window, cx),
            dialog.field(Field::Key, "API 密钥", window, cx),
            label("配置保存在本机用户目录，供所有项目使用。", 11., TEXT_MUTED),
        ];
        if ["TIMELAPSE_BASE_URL", "TIMELAPSE_MODEL", "TIMELAPSE_API_KEY"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
        {
            content.push(
                label(
                    "环境变量会覆盖对应字段，连接测试使用实际生效的配置。",
                    12.,
                    WARNING,
                )
                .into_any_element(),
            );
        }
        if dialog.testing {
            content.push(label("正在连接模型服务…", 12., ACCENT).into_any_element());
        } else if let Some(message) = &dialog.message {
            let (text, color) = match message {
                Ok(text) => (text, SUCCESS),
                Err(text) => (text, DANGER),
            };
            content.push(label(text.clone(), 12., color).into_any_element());
        }
        content
    }

    fn shortcut_settings(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let search = dialog
            .shortcut_search
            .trim()
            .to_lowercase()
            .replace(' ', "");
        let active = dialog.search_active && dialog.focus.is_focused(window);
        let mut result = children![
            label("快捷键总览", 16., TEXT).font_weight(FontWeight::SEMIBOLD),
            label(
                "搜索操作或按键；点击按键并输入新组合。修改后点击保存。",
                11.,
                TEXT_MUTED
            ),
            div()
                .id("shortcut-search")
                .h(px(38.))
                .w_full()
                .flex()
                .items_center()
                .px_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(if active { ACCENT } else { BORDER }))
                .bg(rgb(CANVAS))
                .cursor_text()
                .child(label(
                    if dialog.shortcut_search.is_empty() {
                        "搜索操作名称、分类或快捷键".to_string()
                    } else {
                        dialog.shortcut_search.clone()
                    },
                    13.,
                    if dialog.shortcut_search.is_empty() {
                        TEXT_MUTED
                    } else {
                        TEXT
                    }
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        if let Some(dialog) = &mut this.settings {
                            dialog.search_active = true;
                            dialog.capturing = None;
                            dialog.focus.focus(window);
                            cx.notify();
                        }
                    })
                ),
        ];
        if let Some(message) = &dialog.shortcut_message {
            result.push(label(message.clone(), 11., WARNING).into_any_element());
        }
        let mut count = 0;
        for &(id, title, group) in shortcuts::ACTIONS {
            let binding = dialog
                .shortcut_draft
                .get(id)
                .map(|key| key.display())
                .unwrap_or_default();
            if !search.is_empty()
                && !format!("{title} {group} {binding} {id}")
                    .to_lowercase()
                    .replace(' ', "")
                    .contains(&search)
            {
                continue;
            }
            count += 1;
            let capturing = dialog.capturing.as_deref() == Some(id);
            result.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(label(title, 12., TEXT))
                            .child(label(group, 10., TEXT_MUTED)),
                    )
                    .child(
                        div()
                            .id(id)
                            .w(px(160.))
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(if capturing { ACCENT } else { BORDER }))
                            .bg(rgb(CONTROL))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x2b333e)))
                            .child(label(
                                if capturing {
                                    "请按组合键 · Esc 取消".into()
                                } else {
                                    binding
                                },
                                12.,
                                if capturing { ACCENT } else { TEXT },
                            ))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                if let Some(dialog) = &mut this.settings {
                                    dialog.capturing = Some(id.into());
                                    dialog.search_active = false;
                                    dialog.shortcut_message = None;
                                    dialog.focus.focus(window);
                                    cx.notify();
                                }
                            })),
                    )
                    .into_any_element(),
            );
        }
        if count == 0 {
            result.push(label("没有匹配的快捷键", 12., TEXT_MUTED).into_any_element());
        }
        result
    }

    fn save_shortcuts(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.settings else {
            return;
        };
        match dialog.shortcut_draft.save() {
            Ok(()) => {
                self.shortcuts = dialog.shortcut_draft.clone();
                dialog.capturing = None;
                dialog.shortcut_message = Some("快捷键已保存并立即生效".into());
            }
            Err(error) => dialog.shortcut_message = Some(format!("保存失败：{error:#}")),
        }
        cx.notify();
    }

    pub(super) fn settings_dialog(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let page = dialog.page;
        let content = match page {
            Page::Api => self.api_settings(dialog, window, cx),
            Page::Video => self.video_settings(cx),
            Page::Shortcuts => self.shortcut_settings(dialog, window, cx),
        };
        let nav = |id: &'static str, title: &'static str, target: Page| {
            div()
                .id(id)
                .cursor_pointer()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(if target == page { 0x203247 } else { PANEL }))
                .hover(|s| s.bg(rgb(CONTROL)))
                .child(label(
                    title,
                    13.,
                    if target == page { ACCENT } else { TEXT },
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if let Some(dialog) = &mut this.settings {
                        dialog.page = target;
                        dialog.field = None;
                        dialog.capturing = None;
                        dialog.search_active = false;
                        dialog.focus.focus(window);
                        cx.notify();
                    }
                }))
        };
        let close = |this: &mut TimelapseApp,
                     _: &ClickEvent,
                     window: &mut Window,
                     cx: &mut Context<TimelapseApp>| {
            this.settings = None;
            this.focus_workspace(window);
            cx.notify();
        };
        let footer = div()
            .flex_none()
            .flex()
            .justify_end()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .when(page == Page::Api, |el| {
                el.child(
                    settings_button("api-test", "测试连接", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_api(cx))),
                )
                .child(div().flex_1())
            })
            .when(page == Page::Shortcuts, |el| {
                el.child(
                    settings_button("shortcuts-default", "恢复默认", false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if let Some(dialog) = &mut this.settings {
                                dialog.shortcut_draft = Default::default();
                                dialog.capturing = None;
                                dialog.shortcut_message =
                                    Some("已恢复默认，请点击保存快捷键".into());
                                cx.notify();
                            }
                        },
                    )),
                )
                .child(div().flex_1())
            })
            .child(
                settings_button(
                    "dialog-dismiss",
                    if page == Page::Api {
                        "取消"
                    } else {
                        "关闭"
                    },
                    false,
                )
                .on_click(cx.listener(close)),
            )
            .when(page == Page::Shortcuts, |el| {
                el.child(
                    settings_button("shortcuts-save", "保存快捷键", true).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.save_shortcuts(cx)),
                    ),
                )
            })
            .when(page == Page::Api, |el| {
                el.child(settings_button("api-save", "保存设置", true).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.save_api(window, cx)),
                ))
            });
        div()
            .id("settings-modal")
            .absolute()
            .inset_0()
            .occlude()
            .bg(alpha(0x000000, 0.60))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&dialog.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let capturing = this.settings.as_ref().is_some_and(|dialog| {
                    dialog.page == Page::Shortcuts && dialog.capturing.is_some()
                });
                if event.keystroke.key == "escape" && !capturing {
                    this.settings = None;
                    this.focus_workspace(window);
                } else if let Some(dialog) = &mut this.settings {
                    if dialog.page == Page::Shortcuts {
                        dialog.shortcut_input(event, cx);
                    } else {
                        dialog.input(event, cx);
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .w(px(700.))
                    .h((window.viewport_size().height - px(86.)).min(px(560.)))
                    .overflow_hidden()
                    .rounded_lg()
                    .bg(rgb(SURFACE))
                    .shadow_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(label("全局设置", 16., TEXT).font_weight(FontWeight::SEMIBOLD))
                            .child(button("dialog-close", "×", false).on_click(cx.listener(close))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .flex()
                            .child(
                                div()
                                    .w(px(154.))
                                    .flex_none()
                                    .p_3()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .bg(rgb(PANEL))
                                    .child(nav("settings-api", "智能体 API", Page::Api))
                                    .child(nav("settings-video", "视频组件", Page::Video))
                                    .child(nav("settings-shortcuts", "快捷键", Page::Shortcuts)),
                            )
                            .child(overlay::scroll_view(
                                "settings-scroll",
                                &dialog.scroll[page as usize],
                                content,
                                px(12.),
                            )),
                    )
                    .child(footer)
                    .with_animation("settings-appear", ease_out(150), |panel, t| {
                        panel.opacity(t).mt(px(10. * (1. - t)))
                    }),
            )
    }
}
