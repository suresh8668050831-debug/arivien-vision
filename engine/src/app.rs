//! Entry point: arivien-engine --config /config/arivien.yml

use std::collections::HashSet;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono_tz::Tz;
use clap::Parser;
use log::{error, info, warn};
use serde_json::Value;

use crate::config::{self, get, py_repr, value_repr, Cfg, LoadError};
use crate::engine::{wall_clock, Clock, Engine, Sink};
use crate::notify::Notifier;
use crate::outputs::{build_towers, TowerError, TowerGroup};
use crate::rules::{build_link_rule, build_offline_rule, build_rule, Rule};
use crate::store::AlertStore;
use crate::web::{router, Web};

/// Why the engine cannot start; each becomes one plain "Cannot start:" line.
#[derive(Debug)]
pub enum BuildError {
    Config(String),
    Timezone(String),
    Device(String),
    Hardware(String),
}

impl From<TowerError> for BuildError {
    fn from(e: TowerError) -> Self {
        match e {
            TowerError::Config(m) => BuildError::Config(m),
            TowerError::Device(m) => BuildError::Device(m),
            TowerError::Hardware(m) => BuildError::Hardware(m),
        }
    }
}

pub struct Built {
    pub engine: Arc<Engine>,
    pub tower: Arc<TowerGroup>,
    pub store: Arc<AlertStore>,
    pub notifier: Arc<Notifier>,
    pub site: String,
    pub ui_url: Option<String>,
    pub web_cfg: Value,
}

pub fn build(cfg: &Cfg) -> Result<Built, BuildError> {
    build_with_clock(cfg, wall_clock())
}

pub fn build_with_clock(cfg: &Cfg, clock: Clock) -> Result<Built, BuildError> {
    let tz_name = config::str_or(cfg, "timezone", "Asia/Kolkata");
    let tz = Tz::from_str(&tz_name)
        .map_err(|_| BuildError::Timezone(value_repr(get(cfg, "timezone"))))?;
    let site = config::str_or(cfg, "site_name", "Arivien AI Box");
    let mut rules: Vec<Rule> = match get(cfg, "rules") {
        None => vec![],
        Some(Value::Array(items)) => items
            .iter()
            .map(build_rule)
            .collect::<Result<_, _>>()
            .map_err(BuildError::Config)?,
        Some(_) => return Err(BuildError::Config("'rules' must be a list of rules".into())),
    };
    let offline_cfg = config::section(cfg, "frigate_offline");
    if config::bool_or(&offline_cfg, "enabled", true) {
        rules.push(build_offline_rule(&offline_cfg).map_err(BuildError::Config)?);
    }
    let link_cfg = config::section(cfg, "broker_link");
    if config::bool_or(&link_cfg, "enabled", true) {
        rules.push(build_link_rule(&link_cfg).map_err(BuildError::Config)?);
    }

    check_towers(cfg, &rules)?;
    let tower = Arc::new(build_towers(cfg, clock.clone())?);
    // Losing Frigate or the broker blinds every lane, so system alerts light
    // every tower, not only the main one.
    for r in rules.iter_mut() {
        if r.type_name() == "system" && r.tower {
            r.towers = tower.names();
        }
    }
    let db = config::str_or(cfg, "database", "/data/arivien.db");
    let store = Arc::new(AlertStore::open(&db).map_err(BuildError::Device)?);
    let frigate = config::section(cfg, "frigate");
    let notifier = Arc::new(
        Notifier::new(
            &config::section(cfg, "notify"),
            config::opt_str(&frigate, "api_url").as_deref(),
            tz,
            &site,
            Some(&db),
        )
        .map_err(BuildError::Config)?,
    );
    let configured: HashSet<String> = notifier.channel_names().into_iter().collect();
    for r in &rules {
        let mut missing: Vec<&String> = r
            .notify_channels
            .iter()
            .flatten()
            .filter(|c| !configured.contains(*c))
            .collect();
        missing.sort();
        missing.dedup();
        if !missing.is_empty() {
            warn!(
                target: "arivien",
                "rule {} wants {} but that channel is not set up under 'notify'",
                r.id,
                missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            );
        }
    }

    // Order matters: the store assigns alert ids that the others display.
    let sinks: Vec<Arc<dyn Sink>> = vec![store.clone(), tower.clone(), notifier.clone()];
    let prefix = config::str_or(&config::section(cfg, "mqtt"), "topic_prefix", "frigate");
    let engine = match Engine::new(rules, &prefix, tz, sinks, clock) {
        Ok(e) => Arc::new(e),
        Err(e) => {
            tower.close();
            return Err(BuildError::Config(e));
        }
    };
    Ok(Built {
        engine,
        tower,
        store,
        notifier,
        site,
        ui_url: config::opt_str(&frigate, "ui_url"),
        web_cfg: config::section(cfg, "web"),
    })
}

fn check_towers(cfg: &Cfg, rules: &[Rule]) -> Result<(), BuildError> {
    let mut names: HashSet<String> = HashSet::from(["default".to_string()]);
    if let Some(Value::Object(m)) = get(cfg, "towers") {
        names.extend(m.keys().cloned());
    }
    for r in rules {
        for t in &r.towers {
            if !names.contains(t) {
                return Err(BuildError::Config(format!(
                    "rule {}: tower {} is not configured under 'towers'",
                    py_repr(&r.id),
                    py_repr(t)
                )));
            }
        }
    }
    Ok(())
}

#[derive(Parser, Debug)]
#[command(
    name = "arivien-engine",
    version,
    about = "Arivien Vision alert engine"
)]
pub struct Args {
    #[arg(long, default_value = "/config/arivien.yml")]
    pub config: String,
    #[arg(long, default_value = "0.0.0.0")]
    pub host: String,
    #[arg(long, default_value_t = 8080)]
    pub port: u16,
    #[arg(long = "log-level", default_value = "INFO")]
    pub log_level: String,
    /// validate the config, print the rules and towers, then exit
    #[arg(long)]
    pub check: bool,
    /// ask a running engine on this box whether it is healthy (for Docker)
    #[arg(long)]
    pub healthcheck: bool,
}

fn fatal(message: &str) -> ! {
    error!(target: "arivien", "Cannot start: {}", message);
    std::process::exit(2);
}

/// GET http://127.0.0.1:<port>/healthz with no other tools in the image.
fn healthcheck(port: u16) -> i32 {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let run = || -> std::io::Result<bool> {
        let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.write_all(b"GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")?;
        let mut buf = String::new();
        s.read_to_string(&mut buf)?;
        Ok(buf.starts_with("HTTP/1.1 200") || buf.starts_with("HTTP/1.0 200"))
    };
    match run() {
        Ok(true) => 0,
        _ => 1,
    }
}

pub fn print_check(path: &str, b: &Built) {
    println!("Config OK: {} ({})", path, b.site);
    for r in b.engine.lock().rules.iter() {
        let where_ = r.camera.clone().unwrap_or_else(|| "-".into());
        let towers = if r.towers.is_empty() {
            "none".to_string()
        } else {
            r.towers.join(",")
        };
        let notify = if !r.notify {
            "off".to_string()
        } else {
            r.notify_channels
                .clone()
                .unwrap_or_else(|| vec!["all".into()])
                .join(",")
        };
        println!(
            "  {:<22} {:<15} camera={:<12} towers={}  notify={}",
            r.id,
            r.type_name(),
            where_,
            towers,
            notify
        );
    }
    println!("  towers: {}", b.tower.names().join(", "));
}

pub fn main() {
    let args = Args::parse();
    if args.healthcheck {
        std::process::exit(healthcheck(args.port));
    }
    let level = match crate::logger::parse_level(&args.log_level) {
        Some(l) => l,
        None => {
            eprintln!("Unknown level: {}", py_repr(&args.log_level));
            std::process::exit(2);
        }
    };
    crate::logger::init(level);

    let mut cfg = match config::load(&args.config) {
        Ok(c) => c,
        Err(LoadError::NotFound(f)) => fatal(&format!("file not found: {}", f)),
        Err(LoadError::Yaml(e)) => fatal(&format!("{} is not valid YAML: {}", args.config, e)),
        Err(LoadError::Io(e)) => fatal(&format!("could not open a device or file: {}", e)),
        Err(LoadError::Shape(e)) => fatal(&format!("problem in {}: {}", args.config, e)),
    };
    if args.check {
        // Never touch the live alert database or the message outbox from a
        // check: the real engine may be running next to it.
        cfg["database"] = Value::from(":memory:");
    }
    let built = match build(&cfg) {
        Ok(b) => b,
        Err(BuildError::Config(e)) => fatal(&format!("problem in {}: {}", args.config, e)),
        Err(BuildError::Timezone(tz)) => fatal(&format!(
            "unknown timezone {} (use a name like Asia/Kolkata)",
            tz
        )),
        Err(BuildError::Device(e)) => fatal(&format!("could not open a device or file: {}", e)),
        Err(BuildError::Hardware(e)) => fatal(&format!(
            "the tower driver could not start (is this the right hardware?): {}",
            e
        )),
    };
    {
        let st = built.engine.lock();
        info!(
            target: "arivien",
            "loaded {} rules: {}",
            st.rules.len(),
            st.rules.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
        );
    }
    if args.check {
        print_check(&args.config, &built);
        built.tower.close();
        return;
    }
    let code = serve(&args, &cfg, built);
    std::process::exit(code);
}

fn serve(args: &Args, cfg: &Cfg, b: Built) -> i32 {
    let client = crate::mqtt::start(cfg, b.engine.clone());

    let stop = Arc::new(AtomicBool::new(false));
    let (eng, stop2) = (b.engine.clone(), stop.clone());
    std::thread::Builder::new()
        .name("ticker".into())
        .spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                eng.tick();
            }
        })
        .expect("ticker thread");

    let web = Web::new(
        b.engine.clone(),
        b.tower.clone(),
        b.store.clone(),
        b.ui_url.as_deref(),
        &b.site,
        &b.web_cfg,
    );
    let app = router(web);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            error!(target: "arivien", "could not start the web server: {}", e);
            return 1;
        }
    };
    let addr = format!("{}:{}", args.host, args.port);
    let code = rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                let why = if e.kind() == std::io::ErrorKind::AddrInUse {
                    "address already in use".to_string()
                } else {
                    e.to_string()
                };
                error!(target: "arivien", "could not serve the dashboard on {}: {} ({})", addr, why, e);
                return 1;
            }
        };
        let shutdown = async {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
            tokio::select! {
                _ = term.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        };
        match axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
            Ok(()) => 0,
            Err(e) => {
                error!(target: "arivien", "web server stopped: {}", e);
                1
            }
        }
    });
    stop.store(true, Ordering::Relaxed);
    let _ = client.try_disconnect();
    b.tower.close();
    std::thread::sleep(Duration::from_millis(100));
    rt.shutdown_timeout(Duration::from_secs(1));
    code
}
