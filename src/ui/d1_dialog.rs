//! The dialog that connects to Cloudflare and picks a D1 database.

use anyhow::{Context as _, Result};
use cpui::{IconName, Ui};

use super::{
    Job, Shared,
    dialog::{Outcome, footer},
};
use crate::{
    db::{
        d1::{self, Address, ApiToken, Listed, Remote},
        value::format_bytes,
    },
    i18n::tr,
    secrets,
};

/// The databases of the account that was just connected.
struct Connection {
    account: String,
    token: ApiToken,
    databases: Vec<Listed>,
}

/// The connection, and whether its token could be saved.
type Connected = (Connection, Result<()>);

pub struct D1Dialog {
    account: String,
    token: String,
    connection: Option<Connection>,
    /// The last account used, whose token is probably saved.
    saved_account: Option<String>,
    error: Option<String>,
    connecting: Option<Job<Result<Connected>>>,
    forgetting: Option<Job<Result<()>>>,
    opened: bool,
}

impl D1Dialog {
    pub fn new(shared: &Shared) -> Self {
        let saved_account = shared
            .settings
            .d1
            .first()
            .map(|address| address.account.clone());
        Self {
            account: saved_account.clone().unwrap_or_default(),
            token: String::new(),
            connection: None,
            saved_account,
            error: None,
            connecting: None,
            forgetting: None,
            opened: false,
        }
    }

    fn connect(&mut self, shared: &Shared) {
        if self.connecting.is_some() {
            return;
        }
        let account = self.account.trim().to_lowercase();
        let typed = self.token.trim().to_string();
        if !d1::is_account_id(&account) {
            self.error = Some(tr!("d1.invalid_account"));
            return;
        }
        self.error = None;
        self.connection = None;
        self.connecting = Some(shared.run(move || {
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
            Ok((connection, saved))
        }));
    }

    /// Removes the token and every trace of the account from the settings.
    fn forget(&mut self, shared: &mut Shared) {
        let Some(account) = self.saved_account.take() else {
            return;
        };
        self.connection = None;
        self.account.clear();
        self.token.clear();
        shared
            .settings
            .update(|settings| settings.forget_d1_account(&account));
        self.forgetting = Some(shared.run(move || secrets::delete(&account)));
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) -> Option<Outcome> {
        match Job::poll(&mut self.connecting) {
            Some(Ok((connection, saved))) => {
                self.connection = Some(connection);
                if let Err(error) = saved {
                    shared.error(&error.context(tr!("d1.token_not_saved")));
                }
            }
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        if let Some(Err(error)) = Job::poll(&mut self.forgetting) {
            shared.error(&error);
        }

        ui.text(tr!("d1.hint")).w_fill().text_sm().muted();
        let first = !std::mem::replace(&mut self.opened, true);
        let saved = self.saved_account.is_some();
        ui.column().w_fill().gap(4).children(|ui| {
            ui.text(tr!("d1.account")).text_sm();
            let input = ui
                .text_input(&mut self.account)
                .aria_label(tr!("d1.account"))
                .response();
            if first && !saved {
                ui.focus_on_open(&input);
            }
            if input.changed() {
                // The list belongs to what was typed before.
                self.connection = None;
                self.error = None;
            }
            input.submitted()
        });
        let submitted = ui.column().w_fill().gap(4).children(|ui| {
            ui.text(tr!("d1.token")).text_sm();
            let placeholder = if saved {
                tr!("d1.token_saved")
            } else {
                String::new()
            };
            let input = ui
                .text_input(&mut self.token)
                .password()
                .revealable()
                .placeholder(placeholder)
                .aria_label(tr!("d1.token"))
                .response();
            if first && saved {
                ui.focus_on_open(&input);
            }
            if input.changed() {
                self.connection = None;
                self.error = None;
            }
            input.submitted()
        });
        if saved {
            let forget = ui.button(tr!("d1.forget")).ghost().small();
            if forget.disabled(self.connecting.is_some()).clicked() {
                self.forget(shared);
            }
        }
        if let Some(error) = &self.error {
            ui.alert(error).danger();
        }
        if let Some(chosen) = self.show_databases(ui) {
            return Some(Outcome::Connect(chosen));
        }
        let connecting = self.connecting.is_some();
        match footer(ui, &tr!("d1.show_databases"), false, connecting) {
            Some(false) => return Some(Outcome::Cancelled),
            Some(true) => self.connect(shared),
            None if submitted => self.connect(shared),
            None => {}
        }
        None
    }

    fn show_databases(&self, ui: &mut Ui<'_>) -> Option<Remote> {
        let connection = self.connection.as_ref()?;
        ui.text(match connection.databases.is_empty() {
            true => tr!("d1.empty"),
            false => tr!("d1.choose"),
        })
        .text_sm()
        .muted();
        let mut chosen = None;
        let height = (connection.databases.len() as f32 * 34.).min(260.);
        ui.scroll().w_fill().h(height).children(|ui| {
            for database in &connection.databases {
                ui.key(&database.uuid, |ui| {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let button = ui.button(&database.name).ghost().icon(IconName::Database);
                        if button.clicked() {
                            chosen = Some(database);
                        }
                        ui.spacer();
                        if let Some(size) = database.file_size {
                            ui.text(format_bytes(size as u64)).text_sm().muted();
                        }
                    });
                });
            }
        });
        let database = chosen?;
        Some(Remote {
            address: Address {
                account: connection.account.clone(),
                id: database.uuid.clone(),
                name: database.name.clone(),
            },
            token: connection.token.clone(),
        })
    }
}
