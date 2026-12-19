use crate::{
    engine::{BG, FG, MINT},
    sidebar::{self, Filter},
    surface::{color, Surface},
    switcher, App, Dialog, Msg,
};
use iced::{
    mouse,
    widget::{
        button, column, container, mouse_area, opaque, row, scrollable, stack, text, text_input,
        Column, Row, Space,
    },
    Alignment, Border, Color, Element, Fill, Font, Length, Theme,
};
use std::sync::atomic::Ordering;

const PANEL: u32 = 0x1a202b;
const MUTED: u32 = 0x98a5bb;
const DIM: u32 = 0x79879e;
const ACCENT: u32 = 0x25453f;
const HOVER: u32 = 0x2b3546;
const RED: u32 = 0xff9998;
type El<'a> = Element<'a, Msg>;
fn label<'a>(s: impl Into<String>, size: f32, ink: u32) -> El<'a> {
    text(s.into())
        .size(size)
        .color(color(ink))
        .wrapping(text::Wrapping::None)
        .into()
}
fn strong<'a>(s: impl Into<String>, size: f32, ink: u32) -> El<'a> {
    text(s.into())
        .size(size)
        .font(Font {
            weight: iced::font::Weight::Semibold,
            ..Font::DEFAULT
        })
        .color(color(ink))
        .wrapping(text::Wrapping::None)
        .into()
}
fn fill(hex: u32, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(color(hex).into()),
        border: Border::default().rounded(radius),
        ..Default::default()
    }
}
fn style(bg: u32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, s| button::Style {
        background: match s {
            button::Status::Hovered | button::Status::Pressed => {
                Some(color(if bg == MINT { 0xacf5d8 } else { HOVER }).into())
            }
            _ if bg == 0 => None,
            _ => Some(color(bg).into()),
        },
        border: Border::default().rounded(7),
        ..Default::default()
    }
}
fn btn<'a>(title: &str, msg: Msg) -> El<'a> {
    button(label(title, 13., MUTED))
        .style(style(0))
        .padding([6, 8])
        .on_press(msg)
        .into()
}
fn action<'a>(title: &str, msg: Msg, danger: bool) -> El<'a> {
    button(strong(title, 14., BG))
        .style(style(if danger { RED } else { MINT }))
        .padding([9, 16])
        .on_press(msg)
        .into()
}
fn gap<'a>() -> El<'a> {
    Space::new().width(Fill).into()
}
fn line<'a>() -> El<'a> {
    container(Space::new())
        .height(1)
        .width(Fill)
        .style(fill(0x29303c, 0.))
        .into()
}
fn short(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.into();
    }
    format!(
        "{}…",
        value
            .chars()
            .take(max.saturating_sub(1))
            .collect::<String>()
    )
}
#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Debug)]
pub(super) enum Alert {
    Output,
    Bell,
}
impl Alert {
    fn ink(self) -> u32 {
        match self {
            Self::Bell => 0xffbd72,
            Self::Output => 0x88baff,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Bell => "响铃",
            Self::Output => "新输出",
        }
    }
}

impl App {
    pub(super) fn alert(&self, id: &str) -> Option<Alert> {
        if self.ws.active_id.as_deref() == Some(id) {
            return None;
        }
        let run = self.runs.get(id)?;
        if run.activity.bell.load(Ordering::Relaxed) {
            Some(Alert::Bell)
        } else if run.activity.dirty.load(Ordering::Acquire) {
            Some(Alert::Output)
        } else {
            None
        }
    }

    fn terminal_state(&self, id: &str) -> (&'static str, &'static str, u32) {
        match self.runs.get(id) {
            None if self.starting.contains_key(id) => ("◌", "启动中", 0xffbd72),
            None => ("○", "已停止", DIM),
            Some(r) => {
                let exited = r.exit.is_some();
                if let Some(alert) = self.alert(id) {
                    if exited {
                        ("◆", "已退出", alert.ink())
                    } else {
                        ("●", alert.label(), alert.ink())
                    }
                } else if exited {
                    ("◆", "已退出", DIM)
                } else {
                    ("●", "运行中", MINT)
                }
            }
        }
    }

    fn switcher_view(&self) -> El<'_> {
        let results = self.switcher.results(&self.ws, &self.fields[0]);
        let index = self.switcher.index(&results);
        let count = results.len();
        let mut choices = Column::new().width(Fill);
        for (i, d) in results.into_iter().enumerate() {
            let (mark, status, ink) = self.terminal_state(&d.id);
            let name = if self.ws.active_id.as_ref() == Some(&d.id) {
                format!("{}   ·   当前", short(&d.name, 24))
            } else {
                short(&d.name, 28)
            };
            let group = if d.group.is_empty() {
                "未分组"
            } else {
                &d.group
            };
            let path = if d.cwd.chars().count() > 42 {
                format!(
                    "…{}",
                    d.cwd
                        .chars()
                        .skip(d.cwd.chars().count() - 41)
                        .collect::<String>()
                )
            } else {
                d.cwd.clone()
            };
            let item = row![
                label(mark, 11., ink),
                column![
                    strong(&name, 14., if i == index { MINT } else { FG }),
                    label(format!("{}   ·   {}", short(group, 14), path), 12., MUTED)
                ]
                .spacing(3)
                .width(Fill),
                label(status, 12., ink)
            ]
            .align_y(Alignment::Center)
            .spacing(10);
            choices = choices.push(
                button(container(item).center_y(Fill))
                    .style(style(if i == index { ACCENT } else { 0 }))
                    .padding(iced::Padding::from([4, 14]).right(24))
                    .height(switcher::ROW_HEIGHT)
                    .width(Fill)
                    .on_press(Msg::Select(d.id.clone())),
            );
        }
        let list: El<'_> = if count == 0 {
            container(label(
                if self.ws.terminals.is_empty() {
                    "尚未创建终端"
                } else {
                    "未找到匹配的终端"
                },
                14.,
                MUTED,
            ))
            .width(Fill)
            .height(80)
            .center_x(Fill)
            .center_y(80)
            .into()
        } else {
            scrollable(choices)
                .id(switcher::LIST)
                .height(switcher::ROW_HEIGHT * count.min(self.switcher_rows()) as f32)
                .into()
        };
        let summary = if count == 0 {
            "0".to_string()
        } else {
            format!("{} / {}", index + 1, count)
        };
        let panel = column![
            row![
                strong("切换终端", 18., FG),
                gap(),
                label(summary, 13., MUTED)
            ]
            .align_y(Alignment::Center),
            text_input("搜索名称、分组、标签或目录", &self.fields[0])
                .id("first")
                .padding(10)
                .size(14)
                .on_input(|v| Msg::Field(0, v))
                .on_submit(Msg::Submit),
            list,
            line(),
            row![
                label("↑ ↓  选择     Enter  切换     Esc  取消", 12., MUTED),
                gap(),
                btn("关闭", Msg::Close)
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(10);
        let card = container(panel)
            .padding(18)
            .width(560)
            .style(fill(PANEL, 14.));
        opaque(container(card).center(Fill).style(|_| container::Style {
            background: Some(Color::from_rgba(0., 0., 0., 0.57).into()),
            ..Default::default()
        }))
    }

    fn sidebar_row(&self, d: &crate::model::Definition) -> El<'_> {
        let active = self.ws.active_id.as_ref() == Some(&d.id);
        let (mark, _, ink) = self.terminal_state(&d.id);
        let mut title = column![label(
            short(&d.name, 30),
            14.,
            if active { MINT } else { FG }
        )]
        .spacing(3)
        .width(Fill);
        if !d.tags.is_empty() {
            title = title.push(label(
                short(&format!("#{}", d.tags.join("  #")), 32),
                11.,
                MUTED,
            ))
        }
        let content = row![label(mark, 11., ink), title]
            .spacing(10)
            .align_y(Alignment::Center);
        let item = container(
            button(content)
                .width(Fill)
                .padding([10, 14])
                .style(style(if active { ACCENT } else { 0 }))
                .on_press(Msg::Select(d.id.clone())),
        );
        if active {
            item.id(sidebar::CURRENT).into()
        } else {
            item.into()
        }
    }

    fn side(&self) -> El<'_> {
        let mut items = Column::new().spacing(3).width(Fill);
        let mut pinned = self
            .ws
            .terminals
            .iter()
            .filter(|d| d.pinned && self.visible(&d.id))
            .peekable();
        if pinned.peek().is_some() {
            items = items.push(strong("置顶", 12., MINT));
            for d in pinned {
                items = items.push(self.sidebar_row(d));
            }
        }
        let empty = String::new();
        let groups = std::iter::once(&empty)
            .filter(|_| {
                self.ws
                    .terminals
                    .iter()
                    .any(|d| d.group.is_empty() && !d.pinned)
            })
            .chain(self.ws.groups.iter());
        for group in groups {
            let collapsed = self.ws.collapsed.contains(group);
            let name = if group.is_empty() { "未分组" } else { group };
            let members = self
                .ws
                .terminals
                .iter()
                .filter(|d| !d.pinned && &d.group == group && self.visible(&d.id));
            let mut count = 0;
            let mut unread = 0;
            let mut highest = None;
            for d in members.clone() {
                count += 1;
                if collapsed {
                    if let Some(alert) = self.alert(&d.id) {
                        unread += 1;
                        highest = highest.max(Some(alert));
                    }
                }
            }
            if count == 0 && self.filter != Filter::All {
                continue;
            }
            let badge = match highest {
                Some(alert) => label(format!("● {unread}"), 12., alert.ink()),
                None => label(count.to_string(), 12., DIM),
            };
            let mut head = row![button(
                row![
                    label(if collapsed { "▸" } else { "▾" }, 13., DIM),
                    label(short(name, 16), 13., MUTED),
                    badge
                ]
                .spacing(7)
                .align_y(Alignment::Center)
            )
            .width(Fill)
            .style(style(0))
            .on_press(Msg::Collapse(group.clone()))]
            .align_y(Alignment::Center);
            if !group.is_empty() {
                head = head.push(btn("···", Msg::Open(Dialog::Group(group.clone()))))
            }
            items = items
                .push(Space::new().height(7))
                .push(head.push(btn("＋", Msg::NewIn(group.clone()))));
            if collapsed {
                continue;
            }
            for d in members {
                items = items.push(self.sidebar_row(d));
            }
        }
        if self.filter != Filter::All && !self.ws.terminals.iter().any(|d| self.visible(&d.id)) {
            items = items.push(label(
                if self.filter == Filter::Running {
                    "没有运行中的终端"
                } else {
                    "没有已停止的终端"
                },
                13.,
                DIM,
            ));
        }
        let total = self.runs.values().filter(|r| r.exit.is_none()).count();
        let brand = row![
            container(text(">_").font(Font::MONOSPACE).size(16).color(color(MINT)))
                .style(fill(ACCENT, 8.))
                .padding([6, 8]),
            strong("Terminal Manager", 16., FG)
        ]
        .align_y(Alignment::Center)
        .spacing(10);
        let new = button(
            row![
                strong("＋  新建终端", 14., BG),
                gap(),
                label(
                    if cfg!(target_os = "macos") {
                        "⇧⌘T"
                    } else {
                        "Ctrl ⇧ T"
                    },
                    12.,
                    0x26584a
                )
            ]
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([10, 12])
        .style(style(MINT))
        .on_press(Msg::Open(Dialog::New));
        let search = button(row![
            label("搜索终端", 13., MUTED),
            gap(),
            label(
                if cfg!(target_os = "macos") {
                    "⌘K"
                } else {
                    "Ctrl ⇧ K"
                },
                12.,
                DIM
            )
        ])
        .width(Fill)
        .padding([9, 12])
        .style(style(BG))
        .on_press(Msg::Open(Dialog::Search));
        let mut filters = Row::new().spacing(3);
        for (filter, title) in [
            (Filter::All, "全部"),
            (Filter::Running, "运行中"),
            (Filter::Stopped, "已停止"),
        ] {
            let selected = self.filter == filter;
            filters = filters.push(
                button(
                    container(label(title, 12., if selected { MINT } else { MUTED }))
                        .center_x(Fill),
                )
                .width(Fill)
                .padding([6, 0])
                .style(style(if selected { ACCENT } else { 0 }))
                .on_press(Msg::Filter(filter)),
            );
        }
        let sidebar = column![
            brand,
            Space::new().height(3),
            new,
            search,
            filters,
            row![
                strong("工作空间", 12., DIM),
                gap(),
                btn("＋ 分组", Msg::Open(Dialog::Group(String::new())))
            ]
            .align_y(Alignment::Center),
            scrollable(items).id(sidebar::LIST).height(Fill),
            line(),
            row![
                label(format!("● {total}"), 12., MINT),
                btn(
                    &format!("已归档 {}", self.ws.archived.len()),
                    Msg::Open(Dialog::Archives)
                ),
                gap(),
                btn("设置", Msg::Open(Dialog::Settings))
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(10);
        container(sidebar)
            .width(self.sidebar() - 5.)
            .height(Fill)
            .padding([16, 13])
            .style(fill(PANEL, 0.))
            .into()
    }
    fn center_panel(&self) -> El<'_> {
        let active = self.ws.active();
        let run = self.run();
        let mut header = Row::new()
            .spacing(4)
            .align_y(Alignment::Center)
            .push(btn("☰", Msg::Toggle));
        let mut status = String::from("仅在本机运行");
        let mut size = String::new();
        if let Some(d) = active {
            let id = d.id.clone();
            let title = column![
                strong(short(&d.name, 58), 15., FG),
                label(&d.cwd, 12., MUTED)
            ]
            .spacing(3)
            .width(Fill);
            header = header.push(title);
            if self.starting.contains_key(&id) {
                status = "正在启动 Shell…".into();
            }
            if let Some(r) = run {
                let applied = r.applied_size();
                size = format!("{} × {}", applied.cols, applied.rows);
                header = header.push(btn("查找", Msg::Open(Dialog::Find)));
                if let Some(code) = r.exit {
                    status = format!("Shell 已退出  ·  {code}");
                    header = header.push(btn("重启", Msg::Start(id.clone())))
                } else {
                    status = format!("{}   ·   PID {}", d.shell, r.pid.unwrap_or_default());
                    header = header.push(btn("停止", Msg::Open(Dialog::Stop(id.clone()))))
                }
            }
            header = header
                .push(btn(
                    if d.pinned { "取消置顶" } else { "置顶" },
                    Msg::Pin(id.clone()),
                ))
                .push(btn("编辑", Msg::Open(Dialog::Edit(id.clone()))))
                .push(btn(
                    "归档",
                    Msg::Open(Dialog::Archive(id.clone(), self.instance(&id))),
                ))
                .push(btn("删除", Msg::Open(Dialog::Delete(id))));
        } else {
            header = header.push(label("工作空间", 14., FG))
        }
        if matches!(self.dialog, Some(Dialog::Find)) {
            header = row![
                text_input("查找输出 · Enter 向前，Shift+Enter 向后", &self.fields[0])
                    .id("first")
                    .size(14)
                    .padding(8)
                    .on_input(|v| Msg::Field(0, v)),
                label(
                    match self.find_result {
                        Some(m) if m.total > 0 => format!("{} / {}", m.current, m.total),
                        Some(_) => "无匹配".into(),
                        None if !self.fields[0].is_empty() => "Enter 查找".into(),
                        None => String::new(),
                    },
                    12.,
                    MUTED
                ),
                btn("上一处", Msg::Find(crate::search::Direction::Older)),
                btn("下一处", Msg::Find(crate::search::Direction::Newer)),
                btn("完成", Msg::Close)
            ]
            .spacing(6)
            .align_y(Alignment::Center);
        }
        let content = if let Some(r) = run {
            Element::new(Surface {
                run: r,
                font: self.ws.font_size,
                enabled: self.terminal_focused(),
            })
        } else {
            let (heading, hint, name, msg) = match active {
                Some(d) if self.starting.contains_key(&d.id) => (
                    short(&d.name, 36),
                    "正在启动 Shell，可切换到其他终端。",
                    "取消启动",
                    Msg::CancelStart(d.id.clone(), self.starting[&d.id].key.clone()),
                ),
                Some(d) => (
                    short(&d.name, 36),
                    "终端配置已保留，启动新的交互式 Shell。",
                    "启动终端",
                    Msg::Start(d.id.clone()),
                ),
                None if !self.ws.archived.is_empty() => (
                    "工作空间已清空".into(),
                    "可以恢复已归档的终端，也可以在侧栏新建。",
                    "查看已归档",
                    Msg::Open(Dialog::Archives),
                ),
                None => (
                    "给每个任务，一个终端".into(),
                    "在左侧按项目分组，切换时其他终端继续运行。",
                    "新建第一个终端",
                    Msg::Open(Dialog::New),
                ),
            };
            container(
                column![
                    container(text(">_").font(Font::MONOSPACE).size(30).color(color(MINT)))
                        .style(fill(ACCENT, 16.))
                        .padding([16, 19]),
                    strong(heading, 25., FG),
                    label(hint, 14., MUTED),
                    Space::new().height(4),
                    action(name, msg, false)
                ]
                .spacing(15)
                .align_x(Alignment::Center),
            )
            .center(Fill)
            .into()
        };
        let mut body = column![
            container(header).height(64).center_y(64).padding([0, 12]),
            line(),
            container(content)
                .width(Fill)
                .height(Fill)
                .padding(iced::Padding::from([12, 16]).right(if run.is_some() { 0 } else { 16 }))
        ];
        if let Some(e) = self
            .error
            .as_ref()
            .filter(|_| matches!(self.dialog, None | Some(Dialog::Find)))
        {
            body = body.push(
                container(
                    row![
                        text(e).size(13).color(color(RED)).width(Fill),
                        btn("关闭", Msg::Dismiss)
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(iced::Padding::from([4, 14]).right(24))
                .style(fill(0x37252e, 0.)),
            )
        }
        let mut footer = row![text(status)
            .size(12)
            .color(color(MUTED))
            .wrapping(text::Wrapping::None)
            .width(Fill)]
        .spacing(14)
        .align_y(Alignment::Center);
        if let Some(r) = run {
            if r.resize_error.is_some() {
                footer = footer.push(
                    button(label("尺寸同步失败 · 重试", 12., RED))
                        .padding([0, 4])
                        .style(style(0))
                        .on_press(Msg::Resize(r.key.clone(), r.size)),
                );
            }
            let offset = r.screen.lock().unwrap().term.grid().display_offset();
            if offset != 0 {
                footer = footer.push(
                    button(label(
                        format!("↓  回到最新  ·  距底部 {offset} 行"),
                        12.,
                        MINT,
                    ))
                    .padding(iced::Padding::from([0, 6]))
                    .style(style(0))
                    .on_press(Msg::Scroll(
                        r.key.clone(),
                        alacritty_terminal::grid::Scroll::Bottom,
                    )),
                );
            }
        }
        let persistence: El<'_> = match &self.file {
            crate::WorkspaceFile::Recovery(_) => {
                button(label("备份预览 · 恢复并保存", 12., 0xffbd72))
                    .padding([0, 4])
                    .style(style(0))
                    .on_press(Msg::Open(Dialog::Restore))
                    .into()
            }
            crate::WorkspaceFile::ReadOnly => label("只读 · 配置不会保存", 12., RED),
            crate::WorkspaceFile::Writable(_) if self.unsaved => {
                button(label("未保存 · 重试", 12., RED))
                    .padding([0, 4])
                    .style(style(0))
                    .on_press(Msg::RetrySave)
                    .into()
            }
            _ => label("NATIVE", 11., MINT),
        };
        let footer = footer.push(label(size, 12., DIM)).push(persistence);
        container(body.push(line()).push(container(footer).padding([8, 16])))
            .style(fill(BG, 0.))
            .width(Fill)
            .height(Fill)
            .into()
    }
    fn field<'a>(&'a self, index: usize, name: &str, hint: &str) -> El<'a> {
        let mut input = text_input(hint, &self.fields[index])
            .on_input(move |s| Msg::Field(index, s))
            .size(14)
            .padding(9)
            .on_submit(Msg::Submit);
        if index == 0 {
            input = input.id("first")
        }
        column![label(name, 12., MUTED), input].spacing(5).into()
    }
    fn dialog_view<'a>(&'a self, d: &'a Dialog) -> El<'a> {
        let mut body = Column::new().spacing(12).width(Fill);
        let mut footer = Row::new().spacing(9).align_y(Alignment::Center);
        let mut danger = false;
        let (title, ok) = match d {
            Dialog::New | Dialog::Edit(_) => {
                body = body.push(self.field(0, "名称", "终端名称")).push(
                    row![
                        self.field(1, "分组", "留空则不分组"),
                        self.field(4, "标签", "用逗号分隔")
                    ]
                    .spacing(12),
                );
                let mut choices = Row::new()
                    .spacing(4)
                    .push(btn("清空", Msg::Field(1, String::new())));
                for g in &self.ws.groups {
                    choices = choices.push(btn(&short(g, 16), Msg::Field(1, g.clone())))
                }
                body = body
                    .push(
                        scrollable(choices)
                            .direction(scrollable::Direction::Horizontal(Default::default()))
                            .height(38),
                    )
                    .push(self.field(2, "启动目录", "用户主目录"));
                if let Some(dirs) = self
                    .ws
                    .group_directories
                    .get(&self.fields[1])
                    .filter(|v| !v.is_empty())
                {
                    let mut dirs_view = Column::new();
                    for p in dirs {
                        dirs_view = dirs_view.push(btn(p, Msg::Field(2, p.clone())))
                    }
                    body = body.push(scrollable(dirs_view).height(72))
                }
                body = body.push(self.field(3, "Shell · 下次启动生效", "系统默认 Shell"));
                if let Dialog::Edit(id) = d {
                    footer = footer.push(btn("复制配置新建", Msg::Duplicate(id.clone())));
                }
                if matches!(d, Dialog::New) {
                    ("新建终端", "创建并启动")
                } else {
                    ("编辑终端", "保存")
                }
            }
            Dialog::Group(g) => {
                body = body.push(self.field(0, "分组名称", "项目名称")).push(label(
                    "常用工作目录",
                    12.,
                    MUTED,
                ));
                for (i, path) in self.fields.iter().enumerate().skip(1) {
                    body = body.push(
                        row![
                            text_input("目录路径", path)
                                .size(14)
                                .padding(8)
                                .on_input(move |s| Msg::Field(i, s)),
                            btn("移除", Msg::DropDir(i))
                        ]
                        .spacing(6),
                    )
                }
                body = body.push(btn("＋ 添加目录", Msg::AddDir));
                if g.is_empty() {
                    ("新建分组", "添加")
                } else {
                    footer =
                        footer.push(btn("删除分组", Msg::Open(Dialog::RemoveGroup(g.clone()))));
                    ("编辑分组", "保存")
                }
            }
            Dialog::Search => return self.switcher_view(),
            Dialog::Find => unreachable!("find uses the terminal header"),
            Dialog::ConfirmPaste(_, paste) => {
                let name = self
                    .ws
                    .active()
                    .map(|d| short(&d.name, 32))
                    .unwrap_or_default();
                body = body.push(strong(name, 14., MINT)).push(
                    text(format!(
                        "剪贴板中有 {} 个换行。当前程序未启用括号粘贴，换行可能会立即执行命令。",
                        paste.breaks()
                    ))
                    .size(14)
                    .color(color(MUTED)),
                );
                danger = true;
                ("粘贴包含换行的文本？", "确认粘贴")
            }
            Dialog::Archive(id, _) => {
                if let Ok(def) = self.ws.resolve(id) {
                    body = body.push(strong(short(&def.name, 32), 14., MINT));
                }
                danger = self.starting.contains_key(id) || self.runs.contains_key(id);
                body = body.push(
                    text(if danger {
                        "将结束当前任务并清除屏幕历史。保留终端配置，恢复后需手动启动。"
                    } else {
                        "保留终端配置，可从侧栏底部的已归档列表恢复。"
                    })
                    .size(14)
                    .color(color(MUTED)),
                );
                ("归档终端？", if danger { "停止并归档" } else { "归档" })
            }
            Dialog::Archives => {
                let mut count = 0;
                for def in self
                    .ws
                    .archived
                    .iter()
                    .rev()
                    .filter(|d| d.matches(&self.fields[0]))
                {
                    count += 1;
                    let group = if def.group.is_empty() {
                        "未分组"
                    } else {
                        &def.group
                    };
                    let info = column![
                        strong(short(&def.name, 32), 14., FG),
                        label(short(&format!("{group} · {}", def.cwd), 44), 12., MUTED)
                    ]
                    .spacing(3)
                    .width(Fill);
                    body = body.push(
                        row![info, btn("恢复", Msg::Unarchive(def.id.clone()))]
                            .align_y(Alignment::Center),
                    );
                }
                if count == 0 {
                    body = body.push(label(
                        if self.ws.archived.is_empty() {
                            "暂无归档终端"
                        } else {
                            "没有匹配的归档"
                        },
                        13.,
                        DIM,
                    ));
                }
                ("已归档", "完成")
            }
            Dialog::Restore => {
                body=body.push(text("原工作空间文件缺失或无法读取，当前显示的是本地备份。确认后将保存当前终端配置和预览期间的修改。损坏的原文件会单独保留。").size(14).color(color(MUTED)))
                    .push(label(format!("{} 个终端 · {} 个分组",self.ws.terminals.len(),self.ws.groups.len()),13.,FG));
                ("恢复工作空间？", "恢复并保存")
            }
            Dialog::Settings => {
                body = body
                    .push(self.field(0, "字号  ·  10–24", "14"))
                    .push(self.field(1, "历史行数  ·  下次启动生效", "3000"))
                    .push(text("Ctrl + Tab    切换终端       Shift + Enter    输入换行").size(13))
                    .push(
                        text(if cfg!(target_os = "macos") {
                            "⌘C / ⌘V    复制与粘贴        ⌘B    切换侧栏"
                        } else {
                            "Ctrl Shift C / V    复制与粘贴        Ctrl Shift B    切换侧栏"
                        })
                        .size(13),
                    )
                    .push(
                        text(crate::storage::config_dir().display().to_string())
                            .size(12)
                            .color(color(DIM)),
                    );
                ("工作空间设置", "保存")
            }
            _ => {
                danger = true;
                let (title, hint, ok) = match d {
                    Dialog::Discard => (
                        "工作空间保存失败",
                        "退出将丢失未保存的修改，并结束正在运行的任务。取消后可重试。",
                        "放弃修改并退出",
                    ),
                    Dialog::Stop(_) => (
                        "停止终端？",
                        "当前 Shell 将结束，清除屏幕历史并保留配置。",
                        "停止",
                    ),
                    Dialog::Delete(_) => (
                        "删除终端？",
                        "结束当前任务并删除终端配置，不删除磁盘文件。",
                        "删除",
                    ),
                    Dialog::RemoveGroup(_) => (
                        "删除分组？",
                        "移除分组和目录记录，组内终端将继续运行。",
                        "删除",
                    ),
                    _ => (
                        "退出 Terminal Manager？",
                        "所有运行中的 Shell 将结束，保留终端配置。",
                        "结束并退出",
                    ),
                };
                body = body.push(text(hint).size(14).color(color(MUTED)));
                (title, ok)
            }
        };
        let mut panel = column![strong(title, 19., FG)].spacing(16);
        if matches!(d, Dialog::Archives) {
            panel = panel.push(
                text_input("搜索名称、分组、目录或标签", &self.fields[0])
                    .id("first")
                    .size(14)
                    .padding(9)
                    .on_input(|s| Msg::Field(0, s)),
            );
        }
        panel = panel.push(scrollable(body).id("dialog-body").height(Length::Shrink));
        if let Some(e) = &self.error {
            panel = panel.push(text(e).color(color(RED)).size(13))
        }
        let submit = match d {
            Dialog::ConfirmPaste(_, paste) => Msg::ConfirmPaste(paste.clone()),
            _ => Msg::Submit,
        };
        let mut bottom = footer.push(gap());
        if !matches!(d, Dialog::Archives) {
            bottom = bottom.push(btn("取消", Msg::Close));
        }
        let bottom = bottom.push(action(ok, submit, danger));
        let card = container(panel.push(bottom))
            .padding(22)
            .width(510)
            .max_height(620)
            .style(fill(PANEL, 14.));
        opaque(container(card).center(Fill).style(|_| container::Style {
            background: Some(Color::from_rgba(0., 0., 0., 0.57).into()),
            ..Default::default()
        }))
    }
    pub(super) fn view(&self) -> El<'_> {
        let mut layout = Row::new();
        if !self.hidden {
            let handle = mouse_area(
                container(Space::new())
                    .width(5)
                    .height(Fill)
                    .style(fill(if self.dragging { MINT } else { PANEL }, 0.)),
            )
            .on_press(Msg::Drag(true))
            .interaction(mouse::Interaction::ResizingHorizontally);
            layout = layout.push(self.side()).push(handle)
        }
        let main = layout.push(self.center_panel());
        if let Some(dialog) = self.dialog.as_ref().filter(|d| !matches!(d, Dialog::Find)) {
            stack![main, self.dialog_view(dialog)].into()
        } else {
            main.into()
        }
    }
}
