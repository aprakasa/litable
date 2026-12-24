//! The dialog that connects to Cloudflare and picks a D1 database.

use std::rc::Rc;

use anyhow::Context as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use super::notify_error;
use crate::{
    db::{
        d1::{self, Address, ApiToken, Listed, Remote},
        value::format_bytes,
    },
    i18n::tr,
    secrets,
    settings::Settings,
};

pub type Chosen = Rc<dyn Fn(Remote, &mut Window, &mut App)>;

/// The databases of the account that was just connected.
struct Connection {
    account: String,
    token: ApiToken,
    databases: Vec<Listed>,
}

pub struct D1Dialog {
    account: Entity<InputState>,
    token: Entity<InputState>,
    connection: Option<Connection>,
    /// The last account used, whose token is probably saved.
    saved_account: Option<String>,
    error: Option<SharedString>,
    connecting: bool,
    chosen: Chosen,
    _subscriptions: Vec<Subscription>,
}

impl D1Dialog {
    pub fn open(chosen: Chosen, window: &mut Window, cx: &mut App) {
        let saved_account = cx
            .global::<Settings>()
            .d1
            .first()
            .map(|address| address.account.clone());
        let view = cx.new(|cx| {
            let account = cx.new(|cx| {
                InputState::new(window, cx).default_value(saved_account.clone().unwrap_or_default())
            });
            let token = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(match &saved_account {
                        Some(_) => tr!("d1.token_saved"),
                        None => String::new(),
                    })
            });
            let subscriptions = [&account, &token]
                .map(|input| {
                    cx.subscribe(input, |this: &mut Self, _, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            // The list belongs to what was typed before.
                            this.connection = None;
                            this.error = None;
                            cx.notify();
                        }
                    })
                })
                .into();
            Self {
                account,
                token,
                connection: None,
                saved_account,
                error: None,
                connecting: false,
                chosen,
                _subscriptions: subscriptions,
            }
        });
        let first = match &view.read(cx).saved_account {
            Some(_) => view.read(cx).token.clone(),
            None => view.read(cx).account.clone(),
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let connecting = view.read(cx).connecting;
            dialog
                .title(tr!("d1.title"))
                .w(px(520.))
                .child(view.clone())
                // Enter connects; choosing a database closes the dialog.
                .on_ok({
                    let view = view.clone();
                    move |_, window, cx| {
                        view.update(cx, |view, cx| view.connect(window, cx));
                        false
                    }
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-d1")
                                .outline()
                                .label(tr!("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("connect-d1")
                                .primary()
                                .label(tr!("d1.show_databases"))
                                .loading(connecting)
                                .on_click({
                                    let view = view.clone();
                                    move |_, window, cx| {
                                        view.update(cx, |view, cx| view.connect(window, cx));
                                    }
                                }),
                        ),
                )
        });
        first.update(cx, |input, cx| input.focus(window, cx));
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let account = self.account.read(cx).value().trim().to_lowercase();
        let typed = self.token.read(cx).value().trim().to_string();
        if !d1::is_account_id(&account) {
            self.error = Some(tr!("d1.invalid_account").into());
            cx.notify();
            return;
        }
        self.connecting = true;
        self.error = None;
        self.connection = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let token = match &typed[..] {
                        "" => secrets::load(&account)?.with_context(|| tr!("d1.no_token"))?,
                        typed => ApiToken::new(typed),
                    };
                    let databases = d1::list(&account, &token)?;
                    // Only a token that works is worth keeping.
                    let saved = match &typed[..] {
                        "" => Ok(()),
                        _ => secrets::save(&account, &token),
                    };
                    let connection = Connection {
                        account,
                        token,
                        databases,
                    };
                    anyhow::Ok((connection, saved))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.connecting = false;
                match result {
                    Ok((connection, saved)) => {
                        this.connection = Some(connection);
                        if let Err(error) = saved {
                            let error = error.context(tr!("d1.token_not_saved"));
                            notify_error(&error, window, cx);
                        }
                    }
                    Err(error) => this.error = Some(crate::db::message(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = &self.connection else {
            return;
        };
        let Some(database) = connection.databases.get(ix) else {
            return;
        };
        let remote = Remote {
            address: Address {
                account: connection.account.clone(),
                id: database.uuid.clone(),
                name: database.name.clone(),
            },
            token: connection.token.clone(),
        };
        let chosen = self.chosen.clone();
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| chosen(remote, window, cx));
    }

    /// Removes the token and every trace of the account from the settings.
    fn forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.saved_account.take() else {
            return;
        };
        self.connection = None;
        Settings::update(cx, |settings| settings.forget_d1_account(&account));
        self.account
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.token.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder("", window, cx);
        });
        cx.notify();
        cx.spawn_in(window, async move |_, cx| {
            let result = cx
                .background_spawn(async move { secrets::delete(&account) })
                .await;
            if let Err(error) = result {
                _ = cx.update(|window, cx| notify_error(&error, window, cx));
            }
        })
        .detach();
    }

    fn render_databases(
        &self,
        connection: &Connection,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(match connection.databases.is_empty() {
                        true => tr!("d1.empty"),
                        false => tr!("d1.choose"),
                    }),
            )
            .child(
                v_flex()
                    .id("d1-databases")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .children(
                        connection
                            .databases
                            .iter()
                            .enumerate()
                            .map(|(ix, database)| {
                                let size = database.file_size.map(|size| format_bytes(size as u64));
                                Button::new(SharedString::from(format!("d1-{}", database.name)))
                                    .ghost()
                                    .small()
                                    .w_full()
                                    .justify_start()
                                    .icon(gpui_kit::assets::IconName::Database)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            // Buttons cut off letters like "g".
                                            .line_height(relative(1.5))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .truncate()
                                                    .child(database.name.clone()),
                                            )
                                            .child(div().text_color(muted).children(size)),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.choose(ix, window, cx);
                                    }))
                            }),
                    ),
            )
    }
}

impl Render for D1Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let field = |label: String, input: Input| {
            v_flex()
                .gap_1()
                .child(div().text_sm().child(label.clone()))
                .child(input.aria_label(label))
        };
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(tr!("d1.hint")))
            .child(field(
                tr!("d1.account"),
                Input::new(&self.account).id("d1-account"),
            ))
            .child(field(
                tr!("d1.token"),
                Input::new(&self.token).id("d1-token").mask_toggle(),
            ))
            .when(self.saved_account.is_some(), |this| {
                this.child(
                    h_flex().child(
                        Button::new("forget-d1")
                            .ghost()
                            .xsmall()
                            .label(tr!("d1.forget"))
                            .disabled(self.connecting)
                            .on_click(cx.listener(|this, _, window, cx| this.forget(window, cx))),
                    ),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(Alert::error("d1-error", error))
            })
            .when_some(self.connection.as_ref(), |this, connection| {
                this.child(self.render_databases(connection, cx))
            })
    }
}
