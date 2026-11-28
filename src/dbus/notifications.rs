//! Desktop notification delivery over the session bus.
//!
//! Unlike the UPower change, this is not about cost. Alerts fire a handful of
//! times a day, so spawning `notify-send` was never expensive. What the direct
//! call buys is `replaces_id`: `Notify` returns the identifier of the bubble it
//! created, and passing that identifier back on the next alert of the same kind
//! replaces the bubble instead of stacking a second one beside it.
//!
//! That matters more than it sounds. The entire point of the hysteresis engine
//! is to avoid burying the user in notifications, and a re-fired alert that
//! piles up next to its predecessor undoes that work at the last step.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, Proxy, fdo::DBusProxy};
use zbus::names::UniqueName;
use zbus::zvariant::Value;

use crate::alerts::{AlertFamily, Notification, Notifier, Urgency};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";

/// Application name shown by the notification server.
const APP_NAME: &str = "batmon";

/// Freedesktop notification category, so desktops can group and style these.
const CATEGORY: &str = "device";

/// Let the notification server decide how long a bubble stays up.
const EXPIRE_DEFAULT: i32 = -1;

/// Identifier meaning "this is a new bubble, do not replace anything".
const NO_REPLACEMENT: u32 = 0;

/// Shortest gap between attempts to bind to a notification server.
///
/// A daemon enabled with the user session can start before the desktop's
/// notification service does, and without a retry its alerts would be
/// journal-only until someone restarted it. Alerts are rare enough that
/// retrying on each one costs nothing, and this bound exists only so a machine
/// that genuinely has no bus does not attempt a connection per notification.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(30);

/// A notification ID is only meaningful to the connection that assigned it.
#[derive(Debug)]
struct NotificationId {
    id: u32,
    owner: UniqueName<'static>,
}

/// The most recent bubble identifier per alert family.
#[derive(Debug, Default)]
struct ReplacementIds(HashMap<AlertFamily, NotificationId>);

impl ReplacementIds {
    fn previous(&self, family: AlertFamily) -> Option<&NotificationId> {
        self.0.get(&family)
    }

    /// Remember the identifier the server returned.
    ///
    /// A returned zero means the server declined to give us a handle, so there
    /// is nothing to replace next time and the entry is dropped rather than
    /// stored — passing zero back is what asks for a fresh bubble anyway.
    fn record(&mut self, family: AlertFamily, id: NotificationId) {
        if id.id == NO_REPLACEMENT {
            self.0.remove(&family);
        } else {
            self.0.insert(family, id);
        }
    }

    fn take(&mut self, family: AlertFamily) -> Option<NotificationId> {
        self.0.remove(&family)
    }
}

/// Sends notifications to the desktop, and logs every one regardless.
pub struct DesktopNotifier {
    server: Option<Proxy<'static>>,
    replacements: ReplacementIds,
    /// When binding was last attempted, successfully or not.
    last_attempt: Instant,
}

impl std::fmt::Debug for DesktopNotifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopNotifier")
            .field("connected", &self.server.is_some())
            .finish_non_exhaustive()
    }
}

impl DesktopNotifier {
    /// Connect to the session bus.
    ///
    /// Never fails. A daemon started before a graphical session, or running on a
    /// headless machine, has no notification server to talk to — and the flight
    /// recorder's job is recording, not talking. Alerts still reach the journal.
    #[must_use]
    pub fn connect() -> Self {
        let server = bind();
        if server.is_none() {
            tracing::warn!(
                "no notification server; alerts will be journalled and delivery retried"
            );
        }

        Self {
            server,
            replacements: ReplacementIds::default(),
            last_attempt: Instant::now(),
        }
    }

    /// Send one notification, returning its ID and the connection that owns it.
    fn send(&self, notification: &Notification) -> Option<NotificationId> {
        let server = self.server.as_ref()?;
        let connection = server.connection();
        let previous = self
            .replacements
            .previous(notification.family)
            .filter(|id| {
                DBusProxy::new(connection)
                    .ok()
                    .and_then(|bus| bus.get_name_owner(server.destination().clone()).ok())
                    .is_some_and(|owner| *owner == id.owner)
            });
        // Scope a replacement to the server that allocated its ID, even if
        // the well-known service name changes hands before this call arrives.
        let (destination, replaces) = previous.map_or_else(
            || (server.destination().clone(), NO_REPLACEMENT),
            |id| (id.owner.clone().into(), id.id),
        );

        let hints: HashMap<&str, Value<'_>> = HashMap::from([
            ("urgency", Value::U8(notification.urgency.as_hint())),
            ("category", Value::Str(CATEGORY.into())),
        ]);

        let arguments = (
            APP_NAME,
            replaces,
            notification.icon,
            notification.title.as_str(),
            notification.body.as_str(),
            &[] as &[&str],
            hints,
            EXPIRE_DEFAULT,
        );

        let reply = connection
            .call_method(
                Some(destination),
                PATH,
                Some(INTERFACE),
                "Notify",
                &arguments,
            )
            .and_then(|reply| Ok((reply.body().deserialize()?, reply)));
        match reply {
            Ok((id, reply)) => reply.header().sender().map(|owner| NotificationId {
                id,
                owner: owner.to_owned(),
            }),
            Err(error) => {
                tracing::warn!(%error, title = %notification.title, "notification not delivered");
                None
            }
        }
    }
}

impl Notifier for DesktopNotifier {
    fn deliver(&mut self, notification: &Notification) {
        // Logged before sending, and whether or not sending works. The journal
        // is the durable record; the bubble is a courtesy.
        log(notification);

        // Pick up a notification server that appeared after startup, which is
        // the normal case for a user service enabled at login.
        if self.server.is_none() && self.last_attempt.elapsed() >= RECONNECT_INTERVAL {
            self.last_attempt = Instant::now();
            self.server = bind();
            if self.server.is_some() {
                tracing::info!("notification server appeared; delivery resumed");
            }
        }

        if let Some(id) = self.send(notification) {
            self.replacements.record(notification.family, id);
        }
    }

    fn dismiss(&mut self, family: AlertFamily) {
        let Some(id) = self.replacements.take(family) else {
            return;
        };
        let Some(server) = &self.server else {
            return;
        };
        // The user may already have dismissed the bubble. There is no need to
        // wait for a reply from the desktop in the sampling loop.
        let result = Proxy::new(server.connection(), id.owner, PATH, INTERFACE)
            .and_then(|owner| owner.call_noreply("CloseNotification", &(id.id,)));
        if let Err(error) = result {
            tracing::warn!(%error, ?family, "could not send notification dismissal");
        }
    }
}

/// Bind to the session bus's notification service, if there is one.
///
/// Logs at debug rather than warn: this runs on every retry, and a headless
/// machine failing repeatedly is expected rather than notable.
fn bind() -> Option<Proxy<'static>> {
    match Connection::session() {
        Ok(connection) => match Proxy::new(&connection, SERVICE, PATH, INTERFACE) {
            Ok(proxy) => Some(proxy),
            Err(error) => {
                tracing::debug!(%error, "no notification server on the session bus");
                None
            }
        },
        Err(error) => {
            tracing::debug!(%error, "no session bus");
            None
        }
    }
}

/// Record an alert in the journal at a level matching its urgency.
fn log(notification: &Notification) {
    let title = notification.title.as_str();
    let body = notification.body.as_str();
    match notification.urgency {
        Urgency::Critical => tracing::error!(%title, %body, "alert"),
        Urgency::Normal => tracing::warn!(%title, %body, "alert"),
        Urgency::Low => tracing::info!(%title, %body, "alert"),
    }
}

#[cfg(test)]
mod tests;
