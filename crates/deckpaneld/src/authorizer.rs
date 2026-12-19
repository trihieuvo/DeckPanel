use std::collections::HashMap;

use deckpanel_ipc::POLKIT_ACTION;
use zbus::{Connection, OwnedVariant, Variant};

use crate::traits::{Authorizer, BoxFuture};

const POLKIT_BUS: &str = "org.freedesktop.PolicyKit1";
const POLKIT_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";

/// Allows every caller. Only used with `--session-bus --no-polkit`.
pub struct AllowAllAuthorizer;

impl Authorizer for AllowAllAuthorizer {
    fn authorize<'a>(&'a self, _sender: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

/// Asks polkit's Authority.CheckAuthorization without user interaction.
pub struct PolkitAuthorizer {
    conn: Connection,
}

impl PolkitAuthorizer {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

impl Authorizer for PolkitAuthorizer {
    fn authorize<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, bool> {
        self.authorize_action(sender, POLKIT_ACTION)
    }

    fn authorize_action<'a>(
        &'a self,
        sender: &'a str,
        action: &'a str,
    ) -> BoxFuture<'a, bool> {
        let conn = self.conn.clone();
        let sender = sender.to_owned();
        let action = action.to_owned();
        Box::pin(async move {
            check_authorization(&conn, &sender, &action)
                .await
                .unwrap_or(false)
        })
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
trait Authority {
    fn check_authorization(
        &self,
        subject: &(String, HashMap<String, OwnedVariant>),
        action_id: &str,
        details: &HashMap<String, String>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<(bool, bool, HashMap<String, String>)>;
}

async fn check_authorization(
    conn: &Connection,
    sender: &str,
    action: &str,
) -> zbus::Result<bool> {
    let sender_value = OwnedVariant::try_from(Variant::from(sender.to_owned()))?;
    let subject = (
        "system-bus-name".to_owned(),
        HashMap::from([("name".to_owned(), sender_value)]),
    );
    let details = HashMap::new();
    // Flags 0 means no AllowUserInteraction: a prompt is never shown.
    let proxy = AuthorityProxy::builder(conn)
        .destination(POLKIT_BUS)
        .path(POLKIT_PATH)
        .build()
        .await?;
    let (authorized, _challenge, _details) = proxy
        .check_authorization(&subject, action, &details, 0, "")
        .await?;
    Ok(authorized)
}
