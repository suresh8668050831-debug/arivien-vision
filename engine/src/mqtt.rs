//! The MQTT link to the broker Frigate publishes on.
//!
//! One background thread keeps the connection up (reconnecting with a back-off
//! of 1 to 30 seconds), feeds every message to the engine and reports the link
//! state, so a lost broker raises its own alert.

use std::sync::Arc;
use std::time::Duration;

use log::{debug, error, info, warn};
use rumqttc::{
    Client, ConnectReturnCode, ConnectionError, Event, MqttOptions, Packet, QoS, SubscribeFilter,
};
use serde_json::Value;

use crate::config;
use crate::engine::Engine;

/// Largest message accepted from the broker. Frigate's live-state snapshot is
/// the big one; the engine itself ignores anything over 1 MB of text.
const MAX_INCOMING: usize = 16 * 1024 * 1024;

fn request_live_state(client: &Client, engine: &Engine) {
    // Ask Frigate who is in each zone right now: counts are only sent on
    // change, so without this an already-empty desk would never alarm.
    if engine.has_zone_rules() {
        if let Err(e) = client.try_publish(
            engine.live_state_request_topic(),
            QoS::AtLeastOnce,
            false,
            Vec::<u8>::new(),
        ) {
            warn!(target: "arivien", "could not ask Frigate for its live state: {}", e);
        }
    }
}

fn refused(code: &ConnectReturnCode) -> String {
    match code {
        ConnectReturnCode::NotAuthorized => "Not authorized".into(),
        ConnectReturnCode::BadUserNamePassword => "Bad user name or password".into(),
        other => format!("{:?}", other),
    }
}

/// Start the MQTT thread. Returns the client, which stops the link when dropped.
pub fn start(cfg: &Value, engine: Arc<Engine>) -> Client {
    let m = config::section(cfg, "mqtt");
    let host = config::str_or(&m, "host", "mosquitto");
    let port = config::i64_or(&m, "port", 1883).unwrap_or(1883) as u16;
    let mut opts = MqttOptions::new(
        config::str_or(&m, "client_id", "arivien-engine"),
        host.clone(),
        port,
    );
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_clean_session(true);
    opts.set_max_packet_size(MAX_INCOMING, 1024 * 1024);
    if let Some(user) = config::opt_str(&m, "username").filter(|u| !u.is_empty()) {
        opts.set_credentials(user, config::opt_str(&m, "password").unwrap_or_default());
    }
    let (client, mut connection) = Client::new(opts, 64);
    engine.set_link(false); // not connected yet; alerts if it never connects

    let c = client.clone();
    std::thread::Builder::new()
        .name("mqtt".into())
        .spawn(move || {
            let mut delay = 1u64;
            let mut connected = false;
            let mut warned = false;
            let available = format!("{}/available", engine.prefix);
            for notification in connection.iter() {
                match notification {
                    Ok(Event::Incoming(Packet::ConnAck(ack))) => {
                        if ack.code != ConnectReturnCode::Success {
                            error!(target: "arivien", "MQTT connect failed: {}", refused(&ack.code));
                            engine.set_link(false);
                            continue;
                        }
                        connected = true;
                        warned = false;
                        delay = 1;
                        engine.set_link(true);
                        let subs = engine.subscriptions();
                        info!(target: "arivien", "MQTT connected; subscribing to {} topics", subs.len());
                        if !subs.is_empty() {
                            let filters = subs.into_iter().map(|t| SubscribeFilter::new(t, QoS::AtLeastOnce));
                            if let Err(e) = c.try_subscribe_many(filters) {
                                error!(target: "arivien", "could not subscribe: {}", e);
                            }
                        }
                        request_live_state(&c, &engine);
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        engine.handle_message(&p.topic, &p.payload);
                        // Frigate came (back) online: ask again in case counts were missed.
                        if p.topic == available && String::from_utf8_lossy(&p.payload).trim().eq_ignore_ascii_case("online") {
                            request_live_state(&c, &engine);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        match &e {
                            ConnectionError::ConnectionRefused(code) => {
                                error!(target: "arivien", "MQTT connect failed: {}", refused(code));
                            }
                            _ if connected => {
                                warn!(target: "arivien", "MQTT disconnected ({}); reconnecting", e);
                            }
                            _ if !warned => {
                                warn!(target: "arivien", "MQTT broker {}:{} not reachable ({}); retrying", host, port, e);
                                warned = true;
                            }
                            _ => debug!(target: "arivien", "MQTT still not reachable: {}", e),
                        }
                        connected = false;
                        engine.set_link(false);
                        std::thread::sleep(Duration::from_secs(delay));
                        delay = (delay * 2).min(30);
                    }
                }
            }
        })
        .expect("MQTT thread");
    client
}
