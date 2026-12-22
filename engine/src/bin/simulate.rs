//! Replay a scripted shop-floor scenario as Frigate MQTT messages.
//!
//! Lets you demo the engine, tower light and notifications with no cameras:
//!     arivien-simulate --host localhost [--user u --password p] [--loop]
//! Topic names match the example config/arivien.yml.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use rumqttc::{Client, Event, MqttOptions, Packet, QoS};

const P: &str = "frigate";

/// (seconds to wait before publishing, topic, payload, narration)
fn scenario() -> Vec<(f64, Option<String>, &'static str, &'static str)> {
    let t = |s: &str| Some(format!("{}/{}", P, s));
    vec![
        (0.0, t("available"), "online", "Frigate online"),
        (
            0.0,
            t("packing_station/person"),
            "1",
            "operator at packing station",
        ),
        (0.0, t("stockroom_floor/person"), "0", "stockroom empty"),
        (
            0.0,
            t("bench/classification/white_tray"),
            "correct",
            "tray correct",
        ),
        (
            5.0,
            t("bench/classification/white_tray"),
            "occluded",
            "hand over the tray (ignored)",
        ),
        (
            4.0,
            t("bench/classification/white_tray"),
            "correct",
            "tray correct again",
        ),
        (
            4.0,
            t("bench/classification/white_tray"),
            "wrong_item",
            "amber bottle placed in white tray",
        ),
        (
            8.0,
            t("bench/classification/white_tray"),
            "correct",
            "bottle removed",
        ),
        (
            6.0,
            t("stockroom_floor/person"),
            "1",
            "person enters stockroom",
        ),
        (
            6.0,
            t("stockroom_floor/person"),
            "0",
            "person leaves stockroom",
        ),
        (4.0, t("packing_station/person"), "0", "operator walks away"),
        (20.0, t("packing_station/person"), "1", "operator returns"),
        (20.0, None, "", "scenario finished"),
    ]
}

#[derive(Parser)]
#[command(
    name = "arivien-simulate",
    about = "Replay a shop-floor scenario as Frigate MQTT messages"
)]
struct Args {
    #[arg(long, default_value = "localhost")]
    host: String,
    #[arg(long, default_value_t = 1883)]
    port: u16,
    #[arg(long, env = "MQTT_USER")]
    user: Option<String>,
    #[arg(long, env = "MQTT_PASSWORD")]
    password: Option<String>,
    /// time multiplier, 2 = twice as fast
    #[arg(long, default_value_t = 1.0)]
    speed: f64,
    #[arg(long = "loop")]
    looping: bool,
}

fn main() {
    let a = Args::parse();
    let mut opts = MqttOptions::new("arivien-simulator", a.host.clone(), a.port);
    opts.set_keep_alive(Duration::from_secs(30));
    if let Some(u) = a.user.clone().filter(|u| !u.is_empty()) {
        opts.set_credentials(u, a.password.clone().unwrap_or_default());
    }
    let (client, mut conn) = Client::new(opts, 64);
    let up = Arc::new(AtomicBool::new(false));
    let up2 = up.clone();
    std::thread::spawn(move || {
        for ev in conn.iter() {
            match ev {
                Ok(Event::Incoming(Packet::ConnAck(_))) => up2.store(true, Ordering::Relaxed),
                Ok(_) => {}
                Err(_) => {
                    up2.store(false, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    });
    let t0 = Instant::now();
    while !up.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let speed = if a.speed > 0.0 { a.speed } else { 1.0 };
    loop {
        for (wait, topic, payload, note) in scenario() {
            std::thread::sleep(Duration::from_secs_f64(wait / speed));
            match &topic {
                Some(t) => {
                    let _ = client.publish(
                        t.clone(),
                        QoS::AtLeastOnce,
                        t.ends_with("/available"),
                        payload.as_bytes().to_vec(),
                    );
                    println!("[sim] {}  ({} = {})", note, t, payload);
                }
                None => println!("[sim] {}", note),
            }
        }
        if !a.looping {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(500));
    let _ = client.disconnect();
}
