mod host;
mod sftp;
mod ssh;
mod terminal;

use gpui::prelude::*;
use gpui::{div, px, rgb, Context, Entity, SharedString, Window, WindowOptions};
use gpui_kit::component::*;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::*;

use host::{load_hosts, save_hosts, HostConfig};
use sftp::{SftpConfig, SftpView};
use terminal::TerminalView;

enum TabItem {
    Terminal {
        label: String,
        view: Entity<TerminalView>,
    },
    Sftp {
        label: String,
        view: Entity<SftpView>,
    },
}

impl TabItem {
    fn label(&self) -> &str {
        match self {
            Self::Terminal { label, .. } | Self::Sftp { label, .. } => label,
        }
    }
}

struct ZapTerm {
    hosts: Vec<HostConfig>,
    next_host_id: u64,
    tabs: Vec<TabItem>,
    active_tab: usize,
    sidebar_visible: bool,
    show_add_host: bool,
    form_name: Entity<InputState>,
    form_host: Entity<InputState>,
    form_port: Entity<InputState>,
    form_user: Entity<InputState>,
    form_pass: Entity<InputState>,
    status: SharedString,
}

impl ZapTerm {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let terminal = cx.new(|cx| {
            TerminalView::new(window, cx).expect("failed to initialize terminal")
        });
        let hosts = load_hosts();
        let next_host_id = hosts.iter().map(|h| h.id).max().unwrap_or(0) + 1;
        Self {
            hosts,
            next_host_id,
            tabs: vec![TabItem::Terminal {
                label: "Local".to_string(),
                view: terminal,
            }],
            active_tab: 0,
            sidebar_visible: true,
            show_add_host: false,
            form_name: cx.new(|cx| InputState::new(window, cx).placeholder("Display name")),
            form_host: cx.new(|cx| InputState::new(window, cx).placeholder("Host / IP")),
            form_port: cx.new(|cx| InputState::new(window, cx).placeholder("22")),
            form_user: cx.new(|cx| InputState::new(window, cx).placeholder("Username")),
            form_pass: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Password")
                    .masked(true)
            }),
            status: "Ready".into(),
        }
    }

    fn add_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.form_name.read(cx).value().to_string();
        let host = self.form_host.read(cx).value().to_string();
        let port_str = self.form_port.read(cx).value().to_string();
        let username = self.form_user.read(cx).value().to_string();
        let password = self.form_pass.read(cx).value().to_string();

        if name.trim().is_empty() || host.trim().is_empty() || username.trim().is_empty() {
            self.status = "Name, host and username are required".into();
            return;
        }
        let port = port_str.trim().parse::<u16>().unwrap_or(22);
        let id = self.next_host_id;
        self.next_host_id += 1;
        self.hosts.push(HostConfig {
            id,
            name: name.trim().to_string(),
            host: host.trim().to_string(),
            port,
            username: username.trim().to_string(),
            password,
        });
        save_hosts(&self.hosts);
        self.status = format!("Added host {}", name.trim()).into();

        self.form_name.update(cx, |input, cx| input.set_value("", window, cx));
        self.form_host.update(cx, |input, cx| input.set_value("", window, cx));
        self.form_port.update(cx, |input, cx| input.set_value("", window, cx));
        self.form_user.update(cx, |input, cx| input.set_value("", window, cx));
        self.form_pass.update(cx, |input, cx| input.set_value("", window, cx));
        self.show_add_host = false;
    }

    fn remove_host(&mut self, id: u64) {
        self.hosts.retain(|h| h.id != id);
        save_hosts(&self.hosts);
        self.status = "Host removed".into();
    }

    fn open_ssh(&mut self, config: HostConfig, window: &mut Window, cx: &mut Context<Self>) {
        let label = config.name.clone();
        let view = cx.new(|cx| {
            TerminalView::new_ssh(config, window, cx).expect("failed to create SSH terminal")
        });
        self.status = format!("Connecting to {}", label).into();
        self.tabs.push(TabItem::Terminal { label, view });
        self.active_tab = self.tabs.len() - 1;
    }

    fn open_sftp(&mut self, config: HostConfig, window: &mut Window, cx: &mut Context<Self>) {
        let label = format!("{} SFTP", config.name);
        let sftp_config = SftpConfig {
            host: config.host.clone(),
            port: config.port,
            username: config.username.clone(),
            password: config.password.clone(),
        };
        let view = cx.new(|cx| SftpView::new_connected(sftp_config, window, cx));
        self.tabs.push(TabItem::Sftp { label, view });
        self.active_tab = self.tabs.len() - 1;
        self.status = "SFTP tab opened".into();
    }

    fn new_local_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| {
            TerminalView::new(window, cx).expect("failed to create local terminal")
        });
        self.tabs.push(TabItem::Terminal {
            label: "Local".to_string(),
            view,
        });
        self.active_tab = self.tabs.len() - 1;
        self.status = "New local terminal".into();
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            let view = cx.new(|cx| {
                TerminalView::new(window, cx).expect("failed to create local terminal")
            });
            self.tabs.push(TabItem::Terminal {
                label: "Local".to_string(),
                view,
            });
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.status = "Tab closed".into();
    }
}

impl Render for ZapTerm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let sidebar_width = if self.sidebar_visible { 220.0 } else { 0.0 };
        let content_width = (viewport.width.as_f32() - sidebar_width - 8.0).max(300.0);
        let content_height = (viewport.height.as_f32() - 92.0).max(100.0);

        if let Some(TabItem::Terminal { view, .. }) = self.tabs.get_mut(self.active_tab) {
            view.update(cx, |t, _| t.set_available_size(content_width, content_height));
        }
        let (cols, rows) = match self.tabs.get(self.active_tab) {
            Some(TabItem::Terminal { view, .. }) => view.read(cx).dimensions(),
            _ => (0, 0),
        };

        let labels: Vec<String> = self.tabs.iter().map(|t| t.label().to_string()).collect();
        let active = self.active_tab;
        let tab_count = self.tabs.len();
        let status = self.status.clone();

        div()
            .v_flex()
            .size_full()
            .bg(rgb(0x1a1a1a))
            .text_color(rgb(0xd4d4d4))
            .child(
                div()
                    .h(px(36.0))
                    .flex_shrink_0()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .bg(rgb(0x252526))
                    .border_b_1()
                    .border_color(rgb(0x3c3c3c))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("ZapTerm"),
                    )
                    .child(
                        Button::new("toggle-sidebar")
                            .small()
                            .ghost()
                            .label(if self.sidebar_visible {
                                "Hide Hosts"
                            } else {
                                "Show Hosts"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_visible = !this.sidebar_visible;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(100.0))
                    .h_flex()
                    .when(self.sidebar_visible, |this| {
                        this.child(
                            div()
                                .w(px(220.0))
                                .flex_shrink_0()
                                .v_flex()
                                .bg(rgb(0x252526))
                                .border_r_1()
                                .border_color(rgb(0x3c3c3c))
                                .child(
                                    div()
                                        .h(px(30.0))
                                        .flex_shrink_0()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .px_3()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .child("HOSTS")
                                        .child(
                                            div()
                                                .id("add-host-toggle")
                                                .px_1()
                                                .rounded(px(2.0))
                                                .hover(|s| s.bg(rgb(0x3c3c3c)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.show_add_host = !this.show_add_host;
                                                    cx.notify();
                                                }))
                                                .child("+"),
                                        ),
                                )
                                .when(self.show_add_host, |this| {
                                    this.child(
                                        div()
                                            .v_flex()
                                            .gap_1()
                                            .p_2()
                                            .border_b_1()
                                            .border_color(rgb(0x3c3c3c))
                                            .child(Input::new(&self.form_name))
                                            .child(Input::new(&self.form_host))
                                            .child(Input::new(&self.form_port))
                                            .child(Input::new(&self.form_user))
                                            .child(Input::new(&self.form_pass))
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new("add-host-save")
                                                            .xsmall()
                                                            .primary()
                                                            .label("Save")
                                                            .on_click(cx.listener(|this, _, window, cx| {
                                                                this.add_host(window, cx)
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new("add-host-cancel")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("Cancel")
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.show_add_host = false;
                                                                cx.notify();
                                                            })),
                                                    ),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .id("host-list")
                                        .flex_1()
                                        .overflow_scroll()
                                        .v_flex()
                                        .children(self.hosts.clone().into_iter().map(|host| {
                                            let ssh_host = host.clone();
                                            let sftp_host = host.clone();
                                            let del_id = host.id;
                                            let name = host.name.clone();
                                            let detail = format!("{}@{}:{}", host.username, host.host, host.port);
                                            div()
                                                .id(("host", host.id))
                                                .v_flex()
                                                .gap_1()
                                                .p_2()
                                                .border_b_1()
                                                .border_color(rgb(0x3c3c3c))
                                                .hover(|s| s.bg(rgb(0x2d2d30)))
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .child(name),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(0x9d9d9d))
                                                        .child(detail),
                                                )
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .gap_1()
                                                        .child(
                                                            Button::new(("host-ssh", host.id))
                                                                .xsmall()
                                                                .primary()
                                                                .label("SSH")
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.open_ssh(ssh_host.clone(), window, cx)
                                                                })),
                                                        )
                                                        .child(
                                                            Button::new(("host-sftp", host.id))
                                                                .xsmall()
                                                                .ghost()
                                                                .label("SFTP")
                                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                                    this.open_sftp(sftp_host.clone(), window, cx)
                                                                })),
                                                        )
                                                        .child(
                                                            Button::new(("host-del", host.id))
                                                                .xsmall()
                                                                .ghost()
                                                                .label("X")
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    this.remove_host(del_id);
                                                                    cx.notify();
                                                                })),
                                                        ),
                                                )
                                        }))
                                        .when(self.hosts.is_empty(), |this| {
                                            this.child(
                                                div()
                                                    .p_3()
                                                    .text_xs()
                                                    .text_color(rgb(0x9d9d9d))
                                                    .child("No hosts. Click + to add one."),
                                            )
                                        }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(300.0))
                            .v_flex()
                            .child(
                                div()
                                    .h(px(30.0))
                                    .flex_shrink_0()
                                    .h_flex()
                                    .items_center()
                                    .bg(rgb(0x2d2d30))
                                    .border_b_1()
                                    .border_color(rgb(0x3c3c3c))
                                    .children((0..tab_count).map(|i| {
                                        let bg = if i == active {
                                            rgb(0x1a1a1a)
                                        } else {
                                            rgb(0x2d2d30)
                                        };
                                        div()
                                            .id(("tab-group", i))
                                            .h_full()
                                            .h_flex()
                                            .items_center()
                                            .border_r_1()
                                            .border_color(rgb(0x3c3c3c))
                                            .text_xs()
                                            .child(
                                                div()
                                                    .id(("tab", i))
                                                    .h_full()
                                                    .h_flex()
                                                    .items_center()
                                                    .px_2()
                                                    .bg(bg)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.active_tab = i;
                                                        cx.notify();
                                                    }))
                                                    .child(labels[i].clone()),
                                            )
                                            .child(
                                                div()
                                                    .id(("tab-close", i))
                                                    .h_full()
                                                    .h_flex()
                                                    .items_center()
                                                    .px_1()
                                                    .bg(bg)
                                                    .text_color(rgb(0x9d9d9d))
                                                    .hover(|s| s.text_color(rgb(0xffffff)))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.close_tab(i, window, cx);
                                                        cx.notify();
                                                    }))
                                                    .child("x"),
                                            )
                                    }))
                                    .child(
                                        div()
                                            .id("new-tab")
                                            .px_2()
                                            .text_xs()
                                            .hover(|s| s.bg(rgb(0x3c3c3c)))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.new_local_terminal(window, cx)
                                            }))
                                            .child("+"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("tab-content")
                                    .flex_1()
                                    .min_h(px(100.0))
                                    .p_1()
                                    .child(match self.tabs.get(self.active_tab) {
                                        Some(TabItem::Terminal { view, .. }) => div().size_full().child(view.clone()),
                                        Some(TabItem::Sftp { view, .. }) => div().size_full().child(view.clone()),
                                        None => div().size_full(),
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .h(px(28.0))
                    .flex_shrink_0()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .bg(rgb(0x007acc))
                    .text_xs()
                    .text_color(rgb(0xffffff))
                    .child(div().child(status))
                    .child(div().child(format!("{} x {}", cols, rows)))
                    .child(div().child("UTF-8")),
            )
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(
                        gpui::Bounds::centered(
                            None,
                            gpui::size(px(1280.0), px(800.0)),
                            cx,
                        ),
                    )),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("ZapTerm".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| ZapTerm::new(window, cx)),
            )
            .expect("Failed to open window");
        });
}
