//! The opt-in experimental `[network]` session layer of `icarus-server run`,
//! driven only by this repository's authored probe on IPv4 loopback. Both
//! sides share one model, so passing shows agreement with that model and the
//! native lifecycle, not compatibility with any ICARUS client.
use std::{
    fs,
    io::{BufRead, BufReader},
    net::{SocketAddr, SocketAddrV4, UdpSocket},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use bevy::{
    app::App,
    prelude::{FixedUpdate, IntoScheduleConfigs, Res, ResMut, Resource},
    time::TimeUpdateStrategy,
};
use icarus_bevy::{
    config::{NetworkConfig, ServerConfig},
    experimental::{
        admission::{INVALID_PASSWORD, JoinPassword, SERVER_FULL},
        control_messages::{
            ArchiveText, ControlCodec, ControlMessage, NetIdType, NetIdValue, UniqueNetId,
        },
        handshake::initial_request,
        packet::{PacketConfig, Receiver as PacketReceiver},
        peer_lab::{PeerLab, PeerLabConfig, SHUTTING_DOWN_MESSAGE, SessionCounts},
        probe_client::{ProbeClient, ProbeConfig},
        release::ReleaseProfile,
        session_churn::{ChurnConfig, run_churn, session_cycle},
    },
    network,
    simulation::{SimulationSet, WorldSnapshot, build_app},
};
use serde_json::Value;

#[path = "common/modifier_tick.rs"]
mod modifier_tick;
mod pak_writer;
#[path = "network/player_checkpoints.rs"]
mod player_checkpoints;
#[path = "network/private_leave_proof_cli.rs"]
mod private_leave_proof_cli;
#[path = "common/profile_pressure.rs"]
mod profile_pressure;
#[path = "common/profiles.rs"]
mod profiles;
#[path = "common/c001_scalar_owners.rs"]
mod scalar;

/// Synthetic identity material; asserted never to appear in any record.
const NAME_SENTINEL: &str = "SENTINEL-NAME-5b1e";
const NET_ID_HEX: &str = "0123456789ABCDEF7654";

fn probe_config() -> ProbeConfig {
    ProbeConfig {
        packet: PacketConfig {
            magic_bits: 0,
            receiver: PacketReceiver::Server,
            limits: PeerLabConfig::default().packet.packet.limits,
        },
        codec: ControlCodec::default(),
        handshake_timeout: Duration::from_secs(2),
        handshake_attempts: 3,
        reply_window: Duration::from_secs(3),
        max_datagrams: 1,
    }
}

fn login() -> ControlMessage {
    login_with_url(&format!("?Name={NAME_SENTINEL}"))
}

/// A Login carrying `url` as its options (`?Key=Value...`).
fn login_with_url(url: &str) -> ControlMessage {
    ControlMessage::Login {
        response: ArchiveText::text("0").unwrap(),
        url: ArchiveText::text(url).unwrap(),
        unique_net_id: UniqueNetId {
            kind: NetIdType::Named(ArchiveText::text("STEAM").unwrap()),
            value: NetIdValue::from_hex(NET_ID_HEX).unwrap(),
        },
        platform: ArchiveText::text("").unwrap(),
    }
}

fn connect(server: SocketAddr) -> ProbeClient {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.connect(server).unwrap();
    ProbeClient::connect(socket, probe_config()).unwrap()
}

/// Hello (expecting Challenge) then Login; returns the Login reply.
fn hello_and_login(client: &mut ProbeClient) -> ControlMessage {
    hello_and_send_login(client, login())
}

/// Hello (expecting Challenge) then `login`; returns its reply.
fn hello_and_send_login(client: &mut ProbeClient, login: ControlMessage) -> ControlMessage {
    let report = client.hello(0, "").unwrap();
    assert!(report.hello_acked);
    assert!(matches!(
        report.messages().collect::<Vec<_>>().as_slice(),
        [ControlMessage::Challenge { .. }]
    ));
    client.send_control(&[login], false).unwrap();
    let collected = client.collect(Duration::from_secs(3), 1).unwrap();
    let messages: Vec<_> = collected.messages().cloned().collect();
    assert_eq!(messages.len(), 1, "one reply to Login");
    messages.into_iter().next().unwrap()
}

/// Handshake, Hello, Login (expecting Welcome), then Netspeed and Join in
/// one packet whose acknowledgement is awaited.
fn join(server: SocketAddr) -> ProbeClient {
    join_with(server, login())
}

/// As [`join`], logging in with `login`.
fn join_with(server: SocketAddr, login: ControlMessage) -> ProbeClient {
    let mut client = connect(server);
    let reply = hello_and_send_login(&mut client, login);
    assert!(
        matches!(reply, ControlMessage::Welcome { .. }),
        "{}",
        reply.name()
    );
    let (_, packet_id) = client
        .send_control(
            &[
                ControlMessage::Netspeed { rate: 100_000 },
                ControlMessage::Join,
            ],
            false,
        )
        .unwrap();
    let collected = client.collect(Duration::from_secs(3), 1).unwrap();
    assert!(collected.acked.contains(&packet_id), "Join acknowledged");
    client
}

fn failure_text(message: &ControlMessage) -> String {
    match message {
        ControlMessage::Failure { message } => String::from_utf16_lossy(message.units()),
        other => panic!("expected Failure, got {}", other.name()),
    }
}

fn enabled(port: u16) -> NetworkConfig {
    NetworkConfig {
        enabled: true,
        port,
        ..NetworkConfig::default()
    }
}

/// The production app with the session layer installed from `network`.
fn server_app(network: &NetworkConfig) -> (App, SocketAddr) {
    let config = ServerConfig {
        network: network.clone(),
        ..ServerConfig::default()
    };
    let mut app = build_app(&config, &WorldSnapshot::default()).unwrap();
    let lab = network::bind(&config.network).unwrap().unwrap().lab;
    let address = network::install(&mut app, lab).unwrap();
    assert!(address.ip().is_loopback());
    (app, address)
}

fn counts(app: &App) -> SessionCounts {
    network::session_counts(app.world()).unwrap()
}

/// Run `probe` on its own thread while the app updates on this one; returns
/// the probe result and the largest peer-table size seen between updates.
fn with_server<T: Send + 'static>(
    app: &mut App,
    probe: impl FnOnce() -> T + Send + 'static,
) -> (T, usize) {
    let (done, result) = mpsc::channel();
    let worker = thread::spawn(move || done.send(probe()).unwrap());
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut peak = 0;
    loop {
        app.update();
        peak = peak.max(app.world().resource::<PeerLab>().peer_count());
        if let Ok(value) = result.try_recv() {
            worker.join().unwrap();
            // Process anything the probe sent last (a close, for instance).
            for _ in 0..3 {
                app.update();
                thread::sleep(Duration::from_millis(2));
            }
            return (value, peak);
        }
        assert!(Instant::now() < deadline, "probe did not finish");
        thread::sleep(Duration::from_micros(200));
    }
}

#[test]
fn network_config_defaults_bounds_and_unknown_fields() {
    let defaults = NetworkConfig::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.bind, std::net::Ipv4Addr::LOCALHOST);
    assert_eq!(defaults.max_players, 8);
    assert_eq!(defaults.session_timeout_seconds, 30);
    assert!(ServerConfig::default().validate().is_ok());
    let parsed: ServerConfig = toml::from_str("").unwrap();
    assert_eq!(parsed.network, defaults);
    let parsed: ServerConfig = toml::from_str(
        "[network]\nenabled = true\nbind = \"127.0.0.2\"\nport = 0\nmax_players = 64\nsession_timeout_seconds = 600\n",
    )
    .unwrap();
    assert!(parsed.network.enabled);
    assert_eq!(parsed.network.port, 0);
    assert!(parsed.validate().is_ok());
    for (field, value) in [
        ("max_players", "0"),
        ("max_players", "65"),
        ("session_timeout_seconds", "0"),
        ("session_timeout_seconds", "601"),
        ("bind", "\"0.0.0.0\""),
        ("bind", "\"192.0.2.1\""),
    ] {
        let config: ServerConfig =
            toml::from_str(&format!("[network]\n{field} = {value}\n")).unwrap();
        assert!(config.validate().is_err(), "{field} = {value}");
    }
    for invalid in [
        "[network]\nenabeld = true\n",
        "[network]\nport = 70000\n",
        "[network]\nbind = \"::1\"\n",
        "[network]\nbind = \"localhost\"\n",
        "network = true\n",
    ] {
        assert!(
            toml::from_str::<ServerConfig>(invalid).is_err(),
            "{invalid}"
        );
    }
}

/// `network.join_password`: absent or empty is none; the native bound and
/// character rules refuse at parse time; it is never serialised or shown.
#[test]
fn join_password_config_is_validated_and_never_serialised() {
    let parse = |value: &str| {
        toml::from_str::<ServerConfig>(&format!("[network]\njoin_password = {value}\n"))
    };
    assert!(!NetworkConfig::default().join_password.is_set());
    assert!(!parse("\"\"").unwrap().network.join_password.is_set());
    let set = parse(&format!("\"{PASSWORD_SENTINEL}\"")).unwrap();
    assert!(set.network.join_password.is_set() && set.validate().is_ok());
    assert!(
        set.network.join_password.admits(
            &PASSWORD_SENTINEL
                .to_lowercase()
                .encode_utf16()
                .collect::<Vec<_>>()
        )
    );
    assert!(parse(&format!("\"{}\"", "a".repeat(64))).is_ok());
    for refused in [
        format!("\"{}\"", "a".repeat(65)),
        "\"tab\\there\"".to_owned(),
        "\"line\\nbreak\"".to_owned(),
        "\"nul\\u0000\"".to_owned(),
        "\"why?\"".to_owned(),
    ] {
        let error = parse(&refused).unwrap_err();
        assert!(
            error.message().starts_with("network.join_password must be"),
            "{refused}: {error}"
        );
    }
    // A non-string is refused by the rule alone: serde's own type error
    // would quote the value, and a numeric password is a plausible mistake.
    for refused in [
        "5",
        "123456",
        "-987654",
        "3.25",
        "true",
        "[\"arrayed\"]",
        "{ nested = \"tabled\" }",
        "1979-05-27",
    ] {
        assert_eq!(
            parse(refused).unwrap_err().message(),
            "network.join_password must be a string",
            "{refused}"
        );
    }
    let printed = toml::to_string_pretty(&set).unwrap();
    assert!(!printed.contains(PASSWORD_SENTINEL) && !printed.contains("join_password"));
    let shown = format!("{set:?}");
    assert!(!shown.contains(PASSWORD_SENTINEL), "{shown}");
    assert!(shown.contains("JoinPassword { set: true }"), "{shown}");
}

#[test]
fn check_config_prints_network_section_and_port_override() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server.toml");
    fs::write(&path, "[network]\nenabled = true\nmax_players = 4\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("check-config")
        .arg("--config")
        .arg(&path)
        .args(["--network-port", "0", "--data-dir"])
        .arg(directory.path().join("state"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("[network]"), "{text}");
    let effective: ServerConfig = toml::from_str(&text).unwrap();
    assert_eq!(
        effective.network,
        NetworkConfig {
            enabled: true,
            port: 0,
            max_players: 4,
            ..NetworkConfig::default()
        }
    );
    assert!(!directory.path().join("state").exists());
    fs::write(&path, "[network]\nmax_players = 65\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("check-config")
        .arg("--config")
        .arg(&path)
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn network_input_is_processed_before_simulation_ticks() {
    #[derive(Resource, Default)]
    struct SeenAtInput(Vec<u64>);
    fn record(lab: Res<PeerLab>, mut seen: ResMut<SeenAtInput>) {
        seen.0.push(lab.stats().received);
    }
    let (mut app, address) = server_app(&enabled(0));
    app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1))
        .init_resource::<SeenAtInput>()
        .add_systems(FixedUpdate, record.in_set(SimulationSet::Input));
    app.update();
    app.update();
    let before = app.world().resource::<SeenAtInput>().0.len();
    assert!(before > 0, "fixed ticks ran");
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.send_to(&initial_request(), address).unwrap();
    // Loopback delivery is asynchronous; wait until the datagram is queued.
    thread::sleep(Duration::from_millis(20));
    app.update();
    let seen = &app.world().resource::<SeenAtInput>().0;
    assert_eq!(seen.len(), before + 1, "one fixed tick per update");
    assert_eq!(
        seen.last(),
        Some(&1),
        "the tick saw the datagram polled this update"
    );
}

#[test]
fn ninth_concurrent_session_is_refused_at_admission_with_default_limit() {
    let network = enabled(0);
    assert_eq!(network.max_players, 8);
    let (mut app, address) = server_app(&network);
    let (refusal, _) = with_server(&mut app, move || {
        let joined: Vec<_> = (0..8).map(|_| join(address)).collect();
        let mut ninth = connect(address);
        let refusal = hello_and_login(&mut ninth);
        drop(joined);
        failure_text(&refusal)
    });
    assert_eq!(refusal, SERVER_FULL);
    let counts = counts(&app);
    assert_eq!(
        (counts.welcomes_sent, counts.joins_succeeded, counts.joined),
        (8, 8, 8)
    );
    assert_eq!((counts.admissions_rejected, counts.closed_by_reply), (1, 1));
    assert_eq!((counts.active_peers, counts.peers_rejected), (8, 0));
    assert_eq!(counts.invalid_state_messages, 0);
}

/// Synthetic join password; asserted never to appear in any record.
const PASSWORD_SENTINEL: &str = "Sentinel-Pass-71d3";
/// A password someone wrote without quotes, so TOML reads a number.
const NUMERIC_PASSWORD_SENTINEL: &str = "7139046285";

/// With `network.join_password` set, a Login whose URL lacks the password or
/// carries a wrong one is refused with the original's `Invalid Password`
/// and counted; the right one, in any ASCII case, joins.
#[test]
fn join_password_refuses_wrong_logins_and_admits_the_right_one() {
    let network = NetworkConfig {
        join_password: JoinPassword::new(PASSWORD_SENTINEL).unwrap(),
        ..enabled(0)
    };
    let (mut app, address) = server_app(&network);
    let (refusals, _) = with_server(&mut app, move || {
        let refusals: Vec<String> = [
            format!("?Name={NAME_SENTINEL}"),
            format!("?Name={NAME_SENTINEL}?password=wrong"),
        ]
        .iter()
        .map(|url| {
            let mut client = connect(address);
            failure_text(&hello_and_send_login(&mut client, login_with_url(url)))
        })
        .collect();
        let url = format!(
            "?Name={NAME_SENTINEL}?PASSWORD={}",
            PASSWORD_SENTINEL.to_ascii_uppercase()
        );
        let joined = join_with(address, login_with_url(&url));
        drop(joined);
        refusals
    });
    assert_eq!(refusals, [INVALID_PASSWORD, INVALID_PASSWORD]);
    let locked = counts(&app);
    assert_eq!(locked.closed_by_join_password, 2);
    assert_eq!((locked.admissions_rejected, locked.closed_by_reply), (2, 2));
    assert_eq!(
        (locked.welcomes_sent, locked.joins_succeeded, locked.joined),
        (1, 1, 1)
    );
    let record = serde_json::to_string(&locked).unwrap();
    assert!(!record.contains(PASSWORD_SENTINEL), "{record}");
    // Without a password a stray option is admitted and nothing is counted.
    let (mut open, address) = server_app(&enabled(0));
    with_server(&mut open, move || {
        join_with(address, login_with_url("?Name=A?password=x"));
    });
    let open = counts(&open);
    assert_eq!((open.joins_succeeded, open.closed_by_join_password), (1, 0));
}

/// `run` with a configured join password: the listening record says only
/// that one is set, a wrong Login is refused and counted, the right one
/// joins, and no record carries the password; `check-config` omits it, and
/// configuration errors never quote it.
#[test]
fn production_run_enforces_and_never_prints_the_join_password() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    fs::write(
        &config,
        format!(
            "status_interval_seconds = 1\n[network]\nenabled = true\nport = 0\njoin_password = \"{PASSWORD_SENTINEL}\"\n"
        ),
    )
    .unwrap();
    let checked = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("check-config")
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(checked.status.success());
    let printed = String::from_utf8(checked.stdout).unwrap();
    assert!(!printed.contains(PASSWORD_SENTINEL) && !printed.contains("join_password"));
    for refused in [
        format!("[network]\njoin_password = \"{PASSWORD_SENTINEL}?\"\n"),
        format!(
            "[network]\njoin_password = \"{}\"\n",
            PASSWORD_SENTINEL.repeat(5)
        ),
        format!("[network]\njoin_pasword = \"{PASSWORD_SENTINEL}\"\n"),
        format!(
            "[network]\njoin_password = \"{PASSWORD_SENTINEL}\"\njoin_password = \"{PASSWORD_SENTINEL}\"\n"
        ),
        format!("[network]\njoin_password = \"{PASSWORD_SENTINEL}\\q\"\n"),
        // Not a string: the error must not quote the value either.
        format!("[network]\njoin_password = {NUMERIC_PASSWORD_SENTINEL}\n"),
        format!("[network]\njoin_password = -{NUMERIC_PASSWORD_SENTINEL}.5\n"),
        format!("[network]\njoin_password = [\"{PASSWORD_SENTINEL}\"]\n"),
        format!("[network]\njoin_password = {{ a = \"{PASSWORD_SENTINEL}\" }}\n"),
    ] {
        let bad = directory.path().join("bad.toml");
        fs::write(&bad, &refused).unwrap();
        for mode in ["check-config", "run"] {
            let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
                .arg(mode)
                .arg("--config")
                .arg(&bad)
                .arg("--data-dir")
                .arg(directory.path().join("refused-state"))
                .output()
                .unwrap();
            assert!(!output.status.success(), "{refused}");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(text.contains("parse native configuration"), "{text}");
            assert!(!text.contains(PASSWORD_SENTINEL), "{text}");
            assert!(!text.contains(NUMERIC_PASSWORD_SENTINEL), "{text}");
        }
    }
    assert!(!directory.path().join("refused-state").exists());
    let state = directory.path().join("state");
    let mut server = RunningServer::spawn(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&config)
            .args(["--tick-hz", "120", "--max-ticks", "100000", "--data-dir"])
            .arg(&state),
    );
    let listening = server.event("network_listening");
    assert_eq!(listening["join_password"], true);
    let address: SocketAddr = listening["address"].as_str().unwrap().parse().unwrap();
    let mut refused = connect(address);
    let reply = hello_and_send_login(&mut refused, login_with_url("?password=wrong"));
    assert_eq!(failure_text(&reply), INVALID_PASSWORD);
    let url = format!("?Name={NAME_SENTINEL}?password={PASSWORD_SENTINEL}");
    let client = join_with(address, login_with_url(&url));
    let status = server.wait_for("status with a joined session", |record| {
        record["event"] == "status" && record["sessions"]["joined"] == 1
    });
    assert_eq!(status["sessions"]["closed_by_join_password"], 1);
    assert!(
        Command::new("kill")
            .args(["-TERM", &server.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    assert_eq!(stopped["sessions"]["closed_by_join_password"], 1);
    server.drain();
    for line in &server.seen {
        assert!(!line.contains(PASSWORD_SENTINEL), "{line}");
    }
    drop(client);
}

#[test]
fn thousand_sequential_join_close_cycles_retain_no_sessions() {
    const CYCLES: u64 = 1_000;
    let (mut app, address) = server_app(&enabled(0));
    let started = Instant::now();
    let ((), peak_seen) = with_server(&mut app, move || {
        for _ in 0..CYCLES {
            join(address).close().unwrap();
        }
    });
    let elapsed = started.elapsed();
    let counts = counts(&app);
    let lab = app.world().resource::<PeerLab>();
    eprintln!(
        "{}",
        serde_json::json!({"cycles": CYCLES, "wall_ms": elapsed.as_millis() as u64,
        "final_peers": counts.active_peers, "peak_peers": counts.peak_peers,
        "peak_peers_between_updates": peak_seen, "max_peers": lab.config().max_peers})
    );
    assert_eq!(counts.active_peers, 0);
    assert_eq!((counts.welcomed, counts.joined), (0, 0));
    assert_eq!(
        (
            counts.welcomes_sent,
            counts.joins_succeeded,
            counts.closed_by_client
        ),
        (CYCLES, CYCLES, CYCLES)
    );
    assert_eq!(
        (
            counts.admissions_rejected,
            counts.closed_by_timeout,
            counts.closed_failed
        ),
        (0, 0, 0)
    );
    assert!(counts.peak_peers <= 2, "peak {}", counts.peak_peers);
    assert!(counts.peak_peers <= lab.config().max_peers);
    assert_eq!(lab.stats().peers_created, CYCLES);
}

#[test]
fn joined_session_expires_after_idle_timeout() {
    let network = enabled(0);
    let mut config = network::peer_lab_config(&network);
    config.idle_timeout = Duration::from_millis(100);
    let lab = PeerLab::bind_address(SocketAddrV4::new(network.bind, 0), config).unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let (client, _) = with_server(&mut app, move || join(address));
    assert_eq!(counts(&app).joined, 1);
    thread::sleep(Duration::from_millis(250));
    app.update();
    let counts = counts(&app);
    assert_eq!((counts.active_peers, counts.closed_by_timeout), (0, 1));
    drop(client);
}

/// `[network] pause_when_empty` (native policy carried from other builds'
/// empty clocks, F-1271/F-895; not claimed for the pinned release): refused
/// without `enabled`, off by default and omitted from printed configuration.
#[test]
fn pause_when_empty_config_requires_networking_and_defaults_off() {
    assert!(!NetworkConfig::default().pause_when_empty);
    let parse = |text: &str| toml::from_str::<ServerConfig>(text).unwrap();
    let error = parse("[network]\npause_when_empty = true\n")
        .validate()
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("network.pause_when_empty requires network.enabled"),
        "{error:#}"
    );
    let on = parse("[network]\nenabled = true\npause_when_empty = true\n");
    assert!(on.network.pause_when_empty && on.validate().is_ok());
    let printed = toml::to_string_pretty(&ServerConfig::default()).unwrap();
    assert!(!printed.contains("pause_when_empty"), "{printed}");
    assert!(
        toml::to_string_pretty(&on)
            .unwrap()
            .contains("pause_when_empty = true")
    );
}

/// A paused empty world never reaches a tick target, so `run` refuses
/// `--max-ticks` with the option before any state or socket is opened.
#[test]
fn pause_when_empty_run_refuses_max_ticks_before_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server.toml");
    fs::write(
        &path,
        "[network]\nenabled = true\nport = 0\npause_when_empty = true\n",
    )
    .unwrap();
    let state = directory.path().join("state");
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("run")
        .arg("--config")
        .arg(&path)
        .arg("--data-dir")
        .arg(&state)
        .args(["--max-ticks", "5"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("refuses --max-ticks"), "{stderr}");
    assert!(!state.exists());
}

fn tick(app: &App) -> u64 {
    app.world()
        .resource::<icarus_bevy::simulation::SimulationClock>()
        .tick
}

/// With `pause_when_empty` the world completes no tick while no session is
/// joined; the update whose poll admits the Join ticks once, a joined peer
/// gets one tick per update, and the update that polls the close ticks none.
/// Off, the same empty world ticks every update and has no occupancy state.
#[test]
fn pause_when_empty_ticks_only_while_a_loopback_peer_is_joined() {
    use icarus_bevy::simulation::WorldOccupancy;
    for pause in [false, true] {
        let mut network = enabled(0);
        network.pause_when_empty = pause;
        let (mut app, address) = server_app(&network);
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        // Bevy's first update has no elapsed time, so it never ticks.
        app.update();
        for _ in 0..5 {
            app.update();
        }
        if !pause {
            assert_eq!(tick(&app), 5, "option off: unchanged ticking");
            assert!(app.world().get_resource::<WorldOccupancy>().is_none());
            continue;
        }
        assert_eq!(tick(&app), 0, "empty: no tick");
        assert!(app.world().resource::<WorldOccupancy>().paused());
        let (done, result) = mpsc::channel();
        let worker = thread::spawn(move || done.send(join(address)).unwrap());
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut join_update = None;
        let client = loop {
            let before = tick(&app);
            app.update();
            let joined = counts(&app).joined;
            if joined == 0 {
                assert_eq!(tick(&app), before, "no tick before the Join");
            } else if join_update.is_none() {
                join_update = Some(tick(&app) - before);
            }
            if let Ok(client) = result.try_recv() {
                worker.join().unwrap();
                break client;
            }
            assert!(Instant::now() < deadline, "join did not finish");
            thread::sleep(Duration::from_micros(200));
        };
        assert_eq!(join_update, Some(1), "the Join's own update ticks");
        let joined_at = tick(&app);
        for step in 1..=4 {
            app.update();
            assert_eq!(tick(&app), joined_at + step, "one tick per update");
        }
        assert!(!app.world().resource::<WorldOccupancy>().paused());
        client.close().unwrap();
        // The close may reach the socket any number of updates later: each
        // update before it still ticks once, the one that polls it ticks none.
        let deadline = Instant::now() + Duration::from_secs(60);
        let before_close = loop {
            let before = tick(&app);
            app.update();
            if counts(&app).joined == 0 {
                assert_eq!(tick(&app), before, "the close's update ticks none");
                break before;
            }
            assert_eq!(tick(&app), before + 1, "one tick per update");
            assert!(Instant::now() < deadline, "close was not polled");
            thread::sleep(Duration::from_micros(200));
        };
        for _ in 0..5 {
            app.update();
        }
        assert_eq!(tick(&app), before_close, "frozen while empty");
        let occupancy = app.world().resource::<WorldOccupancy>();
        assert!(occupancy.paused());
        let record = occupancy.record(Instant::now());
        assert_eq!(record["pauses"], 2);
        assert_eq!(record["joined"], 0);
    }
}

#[test]
fn stopped_admission_refuses_new_sessions_and_teardown_is_idempotent() {
    let (mut app, address) = server_app(&enabled(0));
    let (welcomed, _) = with_server(&mut app, move || {
        let joined = join(address);
        let mut welcomed = connect(address);
        let reply = hello_and_login(&mut welcomed);
        assert!(matches!(reply, ControlMessage::Welcome { .. }));
        (joined, welcomed)
    });
    network::stop_admission(app.world_mut());
    network::stop_admission(app.world_mut());
    assert!(!counts(&app).admitting);
    let (mut joined, mut welcomed) = welcomed;
    let (refusal, _) = with_server(&mut app, move || {
        // A new handshake gets no challenge.
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect(address).unwrap();
        let refused = ProbeClient::connect(
            socket,
            ProbeConfig {
                handshake_timeout: Duration::from_millis(100),
                handshake_attempts: 2,
                ..probe_config()
            },
        );
        assert!(refused.is_err());
        // A welcomed session's Join is refused; the joined one stays live.
        welcomed
            .send_control(&[ControlMessage::Join], false)
            .unwrap();
        let collected = welcomed.collect(Duration::from_secs(3), 1).unwrap();
        let reply = collected.messages().next().cloned().unwrap();
        joined.keepalive().unwrap();
        failure_text(&reply)
    });
    assert_eq!(refusal, SHUTTING_DOWN_MESSAGE);
    let live = counts(&app);
    assert_eq!((live.active_peers, live.joined), (1, 1));
    assert_eq!(live.refused_draining, 3);
    let before = network::controller_receive_diagnostics(app.world()).unwrap();
    let first = network::teardown(app.world_mut()).unwrap();
    let after = network::controller_receive_diagnostics(app.world()).unwrap();
    assert_eq!(after, before);
    let second = network::teardown(app.world_mut()).unwrap();
    assert_eq!(
        network::controller_receive_diagnostics(app.world()).unwrap(),
        after
    );
    assert_eq!(first, second);
    assert_eq!((first.active_peers, first.closed_by_shutdown), (0, 1));
    assert!(app.world().get_resource::<PeerLab>().is_none());
    // Updates after teardown are harmless and the socket is released.
    app.update();
    UdpSocket::bind(address).unwrap();
}

struct RunningServer {
    child: Child,
    logs: Receiver<String>,
    seen: Vec<String>,
}

impl RunningServer {
    fn spawn(command: &mut Command) -> Self {
        Self::spawn_with_stdout(command, Stdio::null())
    }

    fn spawn_with_stdout(command: &mut Command, stdout: Stdio) -> Self {
        let mut child = command
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = child.stderr.take().unwrap();
        let (sender, logs) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            logs,
            seen: Vec::new(),
        }
    }

    /// The next record matching `accept`, within ten seconds.
    fn wait_for(&mut self, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = self
                .logs
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| {
                    panic!("waiting for {what}: {error}; seen {:?}", self.seen)
                });
            self.seen.push(line.clone());
            let record: Value = serde_json::from_str(&line).unwrap();
            if accept(&record) {
                return record;
            }
        }
    }

    fn event(&mut self, event: &str) -> Value {
        self.wait_for(event, |record| record["event"] == event)
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "server did not exit");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Every remaining record after exit.
    fn drain(&mut self) {
        while let Ok(line) = self.logs.recv_timeout(Duration::from_secs(2)) {
            self.seen.push(line);
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn server_config(directory: &std::path::Path) -> std::path::PathBuf {
    let path = directory.join("server.toml");
    fs::write(
        &path,
        "status_interval_seconds = 1\n[network]\nenabled = true\nport = 0\n",
    )
    .unwrap();
    path
}

#[test]
fn production_run_admits_a_probe_session_and_saves_on_sigterm() {
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let state = directory.path().join("state");
    let mut server = RunningServer::spawn(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&config)
            .args(["--tick-hz", "120", "--max-ticks", "100000", "--data-dir"])
            .arg(&state),
    );
    let started = server.event("started");
    assert_eq!(started["network_enabled"], true);
    assert_eq!(started["gameplay_ready"], false);
    let listening = server.event("network_listening");
    assert_eq!(listening["max_players"], 8);
    let address: SocketAddr = listening["address"].as_str().unwrap().parse().unwrap();
    assert!(address.ip().is_loopback() && address.port() != 0);
    assert_eq!(listening["version_check"], false);
    assert_eq!(listening["release_build_id"], Value::Null);
    assert_eq!(listening["spawn_points"], 0);
    assert!(listening.get("refused_walk_correction").is_none());

    let client = join(address);
    let status = server.wait_for("status with a joined session", |record| {
        record["event"] == "status" && record["sessions"]["joined"] == 1
    });
    assert_eq!(status["gameplay_ready"], false);
    assert_eq!(status["sessions"]["active_peers"], 1);
    assert_eq!(status["sessions"]["welcomes_sent"], 1);
    assert_eq!(status["sessions"]["admitting"], true);

    assert!(
        Command::new("kill")
            .args(["-TERM", &server.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    let sessions = &stopped["sessions"];
    assert_eq!(sessions["admitting"], false);
    assert_eq!(sessions["active_peers"], 0);
    assert_eq!(sessions["joins_succeeded"], 1);
    assert_eq!(sessions["closed_by_shutdown"], 1);
    assert_eq!(sessions["invalid_state_messages"], 0);
    server.drain();
    assert!(
        server
            .seen
            .iter()
            .any(|line| line.contains("\"event\":\"save_committed\""))
    );
    for line in &server.seen {
        for secret in [NAME_SENTINEL, NET_ID_HEX, &NET_ID_HEX.to_lowercase()] {
            assert!(!line.contains(secret), "{secret} in {line}");
        }
    }
    let store = icarus_bevy::persistence::SnapshotStore::open(&state).unwrap();
    assert!(store.load().unwrap().is_some());
    drop(client);
}

#[test]
fn production_run_with_max_ticks_reports_sessions_and_exits_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let state = directory.path().join("state");
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("run")
        .arg("--config")
        .arg(&config)
        .args(["--compressed", "--max-ticks", "30", "--data-dir"])
        .arg(&state)
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{logs}");
    assert!(logs.contains("\"event\":\"network_listening\""));
    assert!(logs.contains("save_committed"));
    let stopped: Value = logs
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|record| record["event"] == "stopped")
        .unwrap();
    assert_eq!(stopped["sessions"]["active_peers"], 0);
    assert_eq!(stopped["sessions"]["admitting"], false);
    assert_eq!(stopped["gameplay_ready"], false);
}

#[test]
fn network_bind_failure_preserves_durable_world_and_never_starts() {
    use icarus_bevy::persistence::SnapshotStore;

    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();
    for existing in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let config = server_config(directory.path());
        let state = directory.path().join("state");
        let initial = WorldSnapshot {
            tick: 41,
            ..WorldSnapshot::default()
        };
        if existing {
            let mut store = SnapshotStore::open(&state).unwrap();
            store
                .save(&WorldSnapshot {
                    tick: 40,
                    ..WorldSnapshot::default()
                })
                .unwrap();
            store.save(&initial).unwrap();
        }
        let files = || -> std::collections::BTreeMap<_, _> {
            fs::read_dir(&state)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), fs::read(entry.path()).unwrap())
                })
                .collect()
        };
        let before = if existing { Some(files()) } else { None };
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&config)
            .args(["--network-port", &port, "--max-ticks", "1", "--data-dir"])
            .arg(&state)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let logs = String::from_utf8_lossy(&output.stderr);
        assert!(logs.contains("\"event\":\"fatal\""), "{logs}");
        assert!(logs.contains("bind"), "{logs}");
        for event in [
            "started",
            "network_listening",
            "status",
            "save_committed",
            "stopped",
        ] {
            assert!(!logs.contains(&format!("\"event\":\"{event}\"")), "{logs}");
        }
        if let Some(before) = before {
            assert_eq!(files(), before, "bind failure changed committed files");
        } else {
            // World validation precedes listener attachment. A fresh store
            // may acquire its lock directory, but must publish no generation.
            assert_eq!(
                files(),
                std::collections::BTreeMap::from([(
                    std::ffi::OsString::from("server.lock"),
                    Vec::new()
                ),])
            );
        }
        // Reopening also proves the failed child released the writer lock.
        let store = SnapshotStore::open_existing(&state).unwrap();
        assert_eq!(
            store.load().unwrap().map(|loaded| loaded.snapshot),
            existing.then_some(initial)
        );
    }
}

#[test]
fn disabled_network_opens_no_socket_and_reports_no_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["run", "--compressed", "--max-ticks", "3", "--data-dir"])
        .arg(directory.path())
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{logs}");
    assert!(logs.contains("\"network_enabled\":false"));
    assert!(!logs.contains("network_listening"));
    assert!(logs.contains("\"sessions\":null"));
}

/// The repository's release pin, by absolute path.
fn release_toml() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml")
}

fn pinned_server_config(
    directory: &std::path::Path,
    profile: &std::path::Path,
) -> std::path::PathBuf {
    let path = directory.join("server.toml");
    let profile = toml::Value::String(profile.display().to_string());
    fs::write(
        &path,
        format!(
            "status_interval_seconds = 1\n[network]\nenabled = true\nport = 0\nrelease_profile = {profile}\n"
        ),
    )
    .unwrap();
    path
}

/// Start `run` at 240 Hz (the configured maximum) with `config`.
fn spawn_run(config: &std::path::Path, state: &std::path::Path) -> RunningServer {
    RunningServer::spawn(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(config)
            .args(["--tick-hz", "240", "--max-ticks", "1000000", "--data-dir"])
            .arg(state),
    )
}

fn sigterm(server: &RunningServer) {
    assert!(
        Command::new("kill")
            .args(["-TERM", &server.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
}

fn listening_address(server: &mut RunningServer) -> (SocketAddr, Value) {
    let listening = server.event("network_listening");
    let address = listening["address"].as_str().unwrap().parse().unwrap();
    (address, listening)
}

#[test]
fn release_profile_config_parses_and_binds_the_pinned_version() {
    let parsed: ServerConfig =
        toml::from_str("[network]\nrelease_profile = \"config/release.toml\"\n").unwrap();
    assert_eq!(
        parsed.network.release_profile.as_deref(),
        Some(std::path::Path::new("config/release.toml"))
    );
    let empty: ServerConfig = toml::from_str("[network]\nrelease_profile = \"\"\n").unwrap();
    assert!(empty.validate().is_err());
    // Unset stays out of the printed effective configuration.
    let printed = toml::to_string_pretty(&ServerConfig::default()).unwrap();
    assert!(!printed.contains("release_profile"), "{printed}");

    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let bound = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        bound.lab.config().local_network_version,
        Some(profile.pin.network_checksum)
    );
    assert_eq!(bound.release, Some(profile.pin));
    let unpinned = network::bind(&enabled(0)).unwrap().unwrap();
    assert_eq!(unpinned.lab.config().local_network_version, None);
    assert!(unpinned.release.is_none());
}

#[test]
fn pinned_run_upgrades_a_mismatched_hello_and_admits_the_pinned_version() {
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, listening) = listening_address(&mut server);
    assert_eq!(listening["version_check"], true);
    assert_eq!(listening["release_build_id"], profile.pin.build_id);

    let mut mismatched = connect(address);
    let report = mismatched.hello(pinned.wrapping_add(1), "").unwrap();
    assert!(matches!(
        report.messages().collect::<Vec<_>>().as_slice(),
        [ControlMessage::Upgrade { version }] if *version == pinned
    ));
    if let Err((stage, error)) = session_cycle(address, pinned, Duration::from_secs(3)) {
        panic!("{stage:?}: {error:#}");
    }
    let status = server.wait_for("status after both sessions closed", |record| {
        record["event"] == "status"
            && record["sessions"]["closed_by_client"] == 1
            && record["sessions"]["closed_by_reply"] == 1
    });
    assert_eq!(status["sessions"]["active_peers"], 0);
    assert_eq!(status["sessions"]["peers_created"], 2);
    assert_eq!(status["sessions"]["peers_replaced"], 0);
    let close = &status["sessions"]["last_client_control_close"];
    assert_eq!(close["reason"], 0);
    assert_eq!(close["phase"], "awaiting_begin");
    assert_eq!(close["checkpoint_pawn_update_pending"], false);
    assert_eq!(close["own_record_ack"], "unacknowledged");
    let release = &close["frozen_movement_release"];
    assert_eq!(release["state"], "unscheduled");
    assert_eq!(release["sent"], false);
    assert!(release.get("pawn").is_none());
    assert!(release.get("service_pass_reached").is_none());
    sigterm(&server);
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    let sessions = &stopped["sessions"];
    assert_eq!(&sessions["last_client_control_close"], close);
    for (field, value) in [
        ("peers_created", 2),
        ("peers_replaced", 0),
        ("upgrades_sent", 1),
        ("closed_by_reply", 1),
        ("admissions_rejected", 0),
        ("welcomes_sent", 1),
        ("joins_succeeded", 1),
        ("player_controller_opens_sent", 1),
        ("pawn_opens_sent", 1),
        ("game_state_opens_sent", 1),
        ("player_state_opens_sent", 1),
        // Fresh worlds also open the tracker used by new-player completion.
        ("manager_opens_sent", 4),
        ("open_errors", 0),
        ("io_errors", 0),
        ("closed_by_client", 1),
        ("active_peers", 0),
    ] {
        assert_eq!(sessions[field], value, "{field}");
    }
    drop(mismatched);
}

#[test]
fn bad_release_profile_fails_before_bind_and_world_state() {
    // An occupied port proves the order: a bind attempted first would fail
    // with a bind error instead of the profile error.
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port().to_string();
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("invalid-release.toml");
    let pin = fs::read_to_string(release_toml()).unwrap();
    fs::write(
        &invalid,
        pin.replace("network_checksum = ", "network_checksum = 1"),
    )
    .unwrap();
    for profile in [directory.path().join("missing-release.toml"), invalid] {
        let config = pinned_server_config(directory.path(), &profile);
        let state = directory.path().join("state");
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&config)
            .args(["--network-port", &port, "--max-ticks", "1", "--data-dir"])
            .arg(&state)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let logs = String::from_utf8_lossy(&output.stderr);
        assert!(logs.contains("\"event\":\"fatal\""), "{logs}");
        assert!(logs.contains("network.release_profile"), "{logs}");
        assert!(!logs.contains("bind the experimental"), "{logs}");
        assert!(!logs.contains("\"event\":\"started\""), "{logs}");
        assert!(!state.exists());
    }
}

#[test]
fn production_run_survives_two_hundred_sequential_churn_cycles() {
    const CYCLES: u64 = 200;
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let summary = run_churn(&ChurnConfig {
        server: address,
        cycles: CYCLES,
        concurrency: 1,
        network_version: 0,
        step_timeout: Duration::from_secs(2),
    })
    .unwrap();
    let summary = serde_json::to_value(&summary).unwrap();
    eprintln!("{summary}");
    assert_eq!(summary["cycles_succeeded"], CYCLES, "{summary}");
    assert_eq!(summary["cycles_failed"], 0, "{summary}");
    server.wait_for("status after every client close", |record| {
        record["event"] == "status" && record["sessions"]["closed_by_client"] == CYCLES
    });
    sigterm(&server);
    let signalled = server.seen.len();
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    assert_eq!(stopped["gameplay_ready"], false);
    let sessions = &stopped["sessions"];
    assert_eq!(sessions["active_peers"], 0);
    for field in ["welcomes_sent", "joins_succeeded", "closed_by_client"] {
        assert_eq!(sessions[field], CYCLES, "{field}");
    }
    for field in [
        "admissions_rejected",
        "peers_rejected",
        "closed_by_timeout",
        "closed_by_reply",
        "closed_failed",
        "closed_by_shutdown",
        "invalid_state_messages",
        "upgrades_sent",
    ] {
        assert_eq!(sessions[field], 0, "{field}");
    }
    assert!(
        server.seen[signalled..]
            .iter()
            .any(|line| line.contains("\"event\":\"save_committed\"")),
        "final save after SIGTERM"
    );
    let store = icarus_bevy::persistence::SnapshotStore::open(&state).unwrap();
    assert!(store.load().unwrap().is_some());
}

/// Hello with `version`, Login, then Netspeed and Join; returns the datagram
/// answering the Join.
fn join_pinned(server: SocketAddr, version: u32) -> Vec<u8> {
    join_pinned_replies(server, version, 1).remove(0)
}

/// As [`join_pinned`], collecting up to `max` datagrams after the Join.
fn join_pinned_replies(server: SocketAddr, version: u32, max: usize) -> Vec<Vec<u8>> {
    let (client, collected) = join_pinned_open(server, version, max);
    client.close().unwrap();
    collected
}

/// Join on the pinned version and collect up to `max` datagrams after the
/// Join, leaving the session open.
fn join_pinned_open(server: SocketAddr, version: u32, max: usize) -> (ProbeClient, Vec<Vec<u8>>) {
    let mut client = connect(server);
    let report = client.hello(version, "").unwrap();
    assert!(matches!(
        report.messages().collect::<Vec<_>>().as_slice(),
        [ControlMessage::Challenge { .. }]
    ));
    client.send_control(&[login()], false).unwrap();
    let welcome = client.collect(Duration::from_secs(3), 1).unwrap();
    assert!(matches!(
        welcome.messages().collect::<Vec<_>>().as_slice(),
        [ControlMessage::Welcome { .. }]
    ));
    let (_, packet_id) = client
        .send_control(
            &[
                ControlMessage::Netspeed { rate: 100_000 },
                ControlMessage::Join,
            ],
            false,
        )
        .unwrap();
    let collected = client.collect(Duration::from_secs(3), max).unwrap();
    assert!(collected.acked.contains(&packet_id), "Join acknowledged");
    let replies = collected
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    (client, replies)
}

/// Compose the pawn open the lab sends after connection `connection`'s
/// PlayerController open (F-797), with `run`'s pawn content.
fn compose_lab_pawn(
    profile: &ReleaseProfile,
    cache: &mut icarus_bevy::experimental::session_open::NetGuidCache,
    exports: &mut icarus_bevy::experimental::session_open::ConnectionExports,
    connection: u32,
    guids: &icarus_bevy::experimental::session_open::PlayerControllerGuids,
) -> icarus_bevy::experimental::session_open::ComposedActorOpen {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        pawn_open::{PAWN_CHANNEL_INDEX, PawnOpenState, compose_pawn_open},
        peer_lab::{PeerLabAdmission, pawn_key},
    };
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let mut content = network::pawn_content(None).unwrap();
    content.icarus_uid =
        Some(icarus_bevy::actor_uids::FIRST_NATIVE_OBJECT_ID + connection as i32 - 1);
    let state = PawnOpenState {
        key: pawn_key(connection),
        controller: guids.actor,
        player_state: guids.player_state,
        location: network::SPAWN_LOCATION,
        content,
    };
    compose_pawn_open(
        cache,
        exports,
        &plan,
        &state,
        PAWN_CHANNEL_INDEX,
        ByteOrder::Little,
    )
    .unwrap()
}

/// Decode handle 46 from the pawn's actor block, using the same packet framing
/// as the existing exact-byte pawn-open assertions.
fn sent_pawn_uid(profile: &ReleaseProfile, datagrams: &[Vec<u8>]) -> Option<i32> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        pawn_open::PAWN_CHANNEL_INDEX,
        peer_lab::PeerLabAdmission,
        rep_layout::{RepLayoutCodec, RepLayoutLimits, RepValue, read_rep_properties},
    };
    let packet_config = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let actor = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    for bytes in datagrams {
        let packet = read_packet(bytes, &packet_config).unwrap();
        for bunch in packet.bunches {
            if bunch.header.channel_index != PAWN_CHANNEL_INDEX
                || bunch.header.has_package_map_exports
            {
                continue;
            }
            let body = read_actor_bunch_body(&mut bunch.payload.reader(), true, &actor).unwrap();
            let codec = RepLayoutCodec {
                actor,
                checksums: false,
                limits: RepLayoutLimits::default(),
            };
            let properties =
                read_rep_properties(&mut body.blocks[0].payload.reader(), &plan.layout, &codec)
                    .unwrap();
            let uid = properties
                .entries
                .into_iter()
                .find(|entry| entry.handle == 46)
                .unwrap();
            let RepValue::Int(uid) = uid.value else {
                panic!("IcarusUID is an i32")
            };
            return Some(uid);
        }
    }
    None
}

/// Authored actor/inventory-owner recorder bodies; no supplied save or original
/// distribution is read. The UID scan must also cover unreplicated classes.
fn uid_save_payload(records: &[Vec<scalar::Tag>]) -> Vec<u8> {
    use scalar::{Tag, stream, units};
    let records_body: Vec<_> = records
        .iter()
        .flat_map(|fields| {
            let body = [stream(fields), vec![0; 4]].concat();
            stream(&[
                Tag::text(
                    "ComponentClassName",
                    "StrProperty",
                    &units("AuthoredInventoryOwner"),
                ),
                Tag::array(
                    "BinaryData",
                    "ByteProperty",
                    [
                        i32::try_from(body.len()).unwrap().to_le_bytes().to_vec(),
                        body,
                    ]
                    .concat(),
                ),
            ])
        })
        .collect();
    stream(&[Tag::array(
        "StateRecorderBlobs",
        "StructProperty",
        [
            i32::try_from(records.len()).unwrap().to_le_bytes().to_vec(),
            Tag::structure("StateRecorderBlobs", "StateRecorderBlob", records_body).bytes(),
        ]
        .concat(),
    )])
}

#[test]
fn saved_actor_uid_scan_covers_all_recorders_and_rejects_partial_namespaces() {
    use icarus_bevy::prospect::saved_actor_uids_from_payload;
    use scalar::Tag;
    let payload = uid_save_payload(&[
        vec![Tag::integer("IcarusActorGUID", 65_536)],
        vec![Tag::integer("IcarusActorGUID", -1)],
        vec![Tag::integer("IcarusActorGUID", 0)],
        vec![Tag::integer("IcarusActorGUID", 65_536)],
        vec![Tag::integer("IcarusActorGUID", 65_537)],
        vec![Tag::integer("RelevantActorIcarusUID", 123)],
    ]);
    assert_eq!(
        saved_actor_uids_from_payload(&payload).unwrap(),
        [65_536, 65_536, 65_537]
    );
    for invalid in [
        vec![
            Tag::integer("IcarusActorGUID", 1),
            Tag::integer("IcarusActorGUID", 2),
        ],
        vec![Tag::text(
            "IcarusActorGUID",
            "StrProperty",
            &scalar::units("invalid"),
        )],
        vec![{
            let mut field = Tag::integer("IcarusActorGUID", 1);
            field.index = 1;
            field
        }],
        vec![{
            let mut field = Tag::integer("IcarusActorGUID", 1);
            field.payload.pop();
            field
        }],
    ] {
        assert!(
            saved_actor_uids_from_payload(&uid_save_payload(&[
                vec![Tag::integer("IcarusActorGUID", 5)],
                invalid,
            ]))
            .is_err()
        );
    }
}

#[test]
fn pinned_run_pawns_have_distinct_positive_uids_avoiding_the_loaded_save() {
    use icarus_bevy::{
        persistence::SnapshotStore,
        preservation::{PreserveLimits, PreservedSection},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let state = directory.path().join("state");
    let seeded = [65_536, 65_537, 65_538];
    let payload = uid_save_payload(
        &seeded
            .iter()
            .map(|uid| vec![scalar::Tag::integer("IcarusActorGUID", *uid)])
            .collect::<Vec<_>>(),
    );
    let preserved =
        PreservedSection::from_inner_payload(&payload, PreserveLimits::default()).unwrap();
    {
        let mut store = SnapshotStore::open(&state).unwrap();
        store
            .save(&WorldSnapshot {
                schema_version: icarus_bevy::simulation::SNAPSHOT_SCHEMA_REFERENCED,
                preserved_prospect: Some(preserved.into()),
                ..WorldSnapshot::default()
            })
            .unwrap();
    }
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let (first, first_bytes) = join_pinned_open(address, pinned, 7);
    let (second, second_bytes) = join_pinned_open(address, pinned, 7);
    let first_uid = sent_pawn_uid(&profile, &first_bytes).unwrap();
    let second_uid = sent_pawn_uid(&profile, &second_bytes).unwrap();
    assert!(first_uid > 0 && second_uid > 0);
    assert_ne!(first_uid, second_uid);
    assert!(!seeded.contains(&first_uid) && !seeded.contains(&second_uid));
    first.close().unwrap();
    second.close().unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
}

#[test]
fn unprofiled_run_preserves_opaque_actor_values_without_enabling_uids() {
    use icarus_bevy::{
        persistence::SnapshotStore,
        preservation::{PreserveLimits, PreservedSection},
    };
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let state = directory.path().join("state");
    let payload = uid_save_payload(&[vec![scalar::Tag::text(
        "IcarusActorGUID",
        "StrProperty",
        &scalar::units("opaque authored value"),
    )]]);
    assert!(icarus_bevy::prospect::saved_actor_uids_from_payload(&payload).is_err());
    let preserved =
        PreservedSection::from_inner_payload(&payload, PreserveLimits::default()).unwrap();
    {
        let mut store = SnapshotStore::open(&state).unwrap();
        store
            .save(&WorldSnapshot {
                schema_version: icarus_bevy::simulation::SNAPSHOT_SCHEMA_REFERENCED,
                preserved_prospect: Some(preserved.into()),
                ..WorldSnapshot::default()
            })
            .unwrap();
    }
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let client = join(address);
    client.close().unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    let store = SnapshotStore::open(&state).unwrap();
    let restored = store.load().unwrap().unwrap();
    assert_eq!(
        restored
            .snapshot
            .preserved_prospect
            .unwrap()
            .decode()
            .unwrap()
            .to_inner_payload()
            .unwrap(),
        payload
    );
}

fn uid_lab(library: icarus_bevy::actor_uids::ActorUidLibrary) -> (PeerLab, ReleaseProfile) {
    uid_lab_with(library, network::peer_lab_config(&enabled(0)))
}

fn uid_lab_with(
    library: icarus_bevy::actor_uids::ActorUidLibrary,
    config: icarus_bevy::experimental::peer_lab::PeerLabConfig,
) -> (PeerLab, ReleaseProfile) {
    uid_lab_with_content(library, config, network::pawn_content(None).unwrap())
}

fn uid_lab_with_content(
    library: icarus_bevy::actor_uids::ActorUidLibrary,
    config: icarus_bevy::experimental::peer_lab::PeerLabConfig,
    content: icarus_bevy::experimental::pawn_open::PawnContent,
) -> (PeerLab, ReleaseProfile) {
    use icarus_bevy::experimental::{pawn_open::PAWN_CHANNEL_INDEX, peer_lab::PeerLabAdmission};
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let admission = PeerLabAdmission::default();
    let mut lab = PeerLab::bind(0, config.with_release_profile(&profile)).unwrap();
    lab.enable_player_controller_open(
        profile
            .player_controller_open_plan(admission.map_url, network::SPAWN_LOCATION)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    lab.enable_pawn_open(
        profile.pawn_open_plan(admission.map_url).unwrap().unwrap(),
        PAWN_CHANNEL_INDEX,
        content,
    )
    .unwrap();
    lab.enable_actor_uids(library).unwrap();
    (lab, profile)
}

#[test]
fn loopback_pawn_uids_are_distinct_avoid_saved_uids_and_reuse_after_close() {
    use icarus_bevy::actor_uids::ActorUidLibrary;
    // Force bounded random/sequential fallbacks: first gets 7, second gets 8;
    // after the first closes, a later random draw can grant 7 again.
    let (mut lab, profile) = uid_lab(ActorUidLibrary::with_random(|| 7));
    let pinned = profile.pin.network_checksum;
    let seeded: Vec<_> = (65_536..=65_540).collect();
    let payload = uid_save_payload(
        &seeded
            .iter()
            .map(|uid| vec![scalar::Tag::integer("IcarusActorGUID", *uid)])
            .collect::<Vec<_>>(),
    );
    lab.seed_actor_uids(icarus_bevy::prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let ((first, first_bytes, second, second_bytes), _) = with_server(&mut app, move || {
        let (first, first_bytes) = join_pinned_open(address, pinned, 2);
        let (second, second_bytes) = join_pinned_open(address, pinned, 2);
        (first, first_bytes, second, second_bytes)
    });
    let first_uid = sent_pawn_uid(&profile, &first_bytes).unwrap();
    let second_uid = sent_pawn_uid(&profile, &second_bytes).unwrap();
    assert_eq!((first_uid, second_uid), (7, 8));
    assert!(!seeded.contains(&first_uid) && !seeded.contains(&second_uid));
    with_server(&mut app, move || first.close().unwrap());
    assert_eq!(counts(&app).closed_by_client, 1);
    let ((third, third_bytes), _) =
        with_server(&mut app, move || join_pinned_open(address, pinned, 2));
    assert_eq!(sent_pawn_uid(&profile, &third_bytes), Some(first_uid));
    with_server(&mut app, move || {
        second.close().unwrap();
        third.close().unwrap();
    });
    assert_eq!(counts(&app).closed_by_client, 3);
    assert_eq!(
        app.world().resource::<PeerLab>().stats().pawn_open_errors,
        0
    );
}

/// Join one pinned peer from a socket bound to `local`, returning the client.
fn join_pinned_from(local: SocketAddr, server: SocketAddr, version: u32) -> ProbeClient {
    let socket = UdpSocket::bind(local).unwrap();
    socket.connect(server).unwrap();
    let mut client = ProbeClient::connect(socket, probe_config()).unwrap();
    client.hello(version, "").unwrap();
    client.send_control(&[login()], false).unwrap();
    client.collect(Duration::from_secs(3), 1).unwrap();
    let (_, packet_id) = client
        .send_control(
            &[
                ControlMessage::Netspeed { rate: 100_000 },
                ControlMessage::Join,
            ],
            false,
        )
        .unwrap();
    let collected = client.collect(Duration::from_secs(3), 2).unwrap();
    assert!(collected.acked.contains(&packet_id), "Join acknowledged");
    client
}

fn claimed(app: &App) -> Vec<i32> {
    app.world()
        .resource::<PeerLab>()
        .claimed_actor_uids()
        .to_vec()
}

#[test]
fn pawn_uids_are_freed_on_idle_expiry_replacement_and_shutdown() {
    use icarus_bevy::actor_uids::{ActorUidLibrary, FIRST_NATIVE_OBJECT_ID};
    let mut config = network::peer_lab_config(&enabled(0));
    config.idle_timeout = Duration::from_millis(150);
    // One claim slot: a leaked UID would refuse every later pawn open.
    let (lab, profile) = uid_lab_with(ActorUidLibrary::with_limit(1, || 7).unwrap(), config);
    let pinned = profile.pin.network_checksum;
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let server = network::install(&mut app, lab).unwrap();

    // Idle expiry.
    let (client, _) = with_server(&mut app, move || join_pinned_open(server, pinned, 2).0);
    assert_eq!(claimed(&app), [FIRST_NATIVE_OBJECT_ID]);
    thread::sleep(Duration::from_millis(300));
    app.update();
    assert_eq!(counts(&app).closed_by_timeout, 1);
    assert!(claimed(&app).is_empty());
    drop(client);

    // Replacement: the same address completes a new handshake.
    let local = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let (client, _) = with_server(&mut app, move || join_pinned_from(local, server, pinned));
    assert_eq!(claimed(&app), [FIRST_NATIVE_OBJECT_ID + 1]);
    drop(client);
    let (client, _) = with_server(&mut app, move || {
        let socket = UdpSocket::bind(local).unwrap();
        socket.connect(server).unwrap();
        ProbeClient::connect(socket, probe_config()).unwrap()
    });
    assert_eq!(app.world().resource::<PeerLab>().stats().peers_replaced, 1);
    assert!(claimed(&app).is_empty());
    drop(client);

    // Shutdown.
    let (client, _) = with_server(&mut app, move || join_pinned_open(server, pinned, 2).0);
    assert_eq!(claimed(&app), [FIRST_NATIVE_OBJECT_ID + 2]);
    // The unjoined replacement connection is still live, too.
    assert_eq!(app.world_mut().resource_mut::<PeerLab>().shutdown(), 2);
    assert!(claimed(&app).is_empty());
    assert_eq!(
        app.world().resource::<PeerLab>().stats().pawn_open_errors,
        0
    );
    drop(client);
}

#[test]
fn loopback_pawn_uid_capacity_and_nonpositive_grants_refuse_the_open() {
    use icarus_bevy::actor_uids::ActorUidLibrary;
    for (index, library) in [
        ActorUidLibrary::with_limit(0, || 0).unwrap(),
        ActorUidLibrary::with_random(|| 0),
    ]
    .into_iter()
    .enumerate()
    {
        let (mut lab, profile) = uid_lab(library);
        if index == 1 {
            lab.seed_actor_uids([65_536, 65_537]).unwrap();
        }
        let pinned = profile.pin.network_checksum;
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let ((client, bytes), _) =
            with_server(&mut app, move || join_pinned_open(address, pinned, 1));
        assert_eq!(sent_pawn_uid(&profile, &bytes), None);
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(stats.player_controller_opens_sent, 1);
        assert_eq!(stats.pawn_opens_sent, 0);
        assert_eq!(stats.pawn_open_errors, 1);
        with_server(&mut app, move || client.close().unwrap());
    }
}

/// Compose the GameState open the lab sends after each PlayerController open
/// (F-794), with `world_time` for the lab-written handle 19.
fn compose_lab_game_state(
    profile: &ReleaseProfile,
    cache: &mut icarus_bevy::experimental::session_open::NetGuidCache,
    exports: &mut icarus_bevy::experimental::session_open::ConnectionExports,
    world_time: f32,
    rich_presence: Option<icarus_bevy::experimental::rep_layout::RepValue>,
) -> icarus_bevy::experimental::session_open::ComposedActorOpen {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        game_state_open::{GAME_STATE_CHANNEL_INDEX, compose_game_state_open, handle},
        peer_lab::PeerLabAdmission,
        rep_layout::RepValue,
    };
    let plan = profile
        .game_state_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let mut state = network::game_state_values().unwrap();
    state.values.insert(
        handle::WORLD_TIME_SECONDS,
        RepValue::Float(world_time.to_bits()),
    );
    // Each run draws its own RichPresenceGUID (F-912): compose with the
    // sent one when comparing bits.
    if let Some(value) = rich_presence {
        state.values.insert(handle::RICH_PRESENCE_GUID, value);
    }
    // The lab references its managers from the GameState (F-859).
    for (slot, _) in lab_manager_plans(profile) {
        slot.reference_from(&mut state.managers);
    }
    compose_game_state_open(
        cache,
        exports,
        &plan,
        &state,
        GAME_STATE_CHANNEL_INDEX,
        ByteOrder::Little,
    )
    .unwrap()
}

/// The lab's world manager plans (F-859).
fn lab_manager_plans(
    profile: &ReleaseProfile,
) -> Vec<(
    icarus_bevy::experimental::manager_open::ManagerSlot,
    icarus_bevy::experimental::manager_open::ManagerOpenPlan,
)> {
    profile
        .manager_open_plans(
            icarus_bevy::experimental::peer_lab::PeerLabAdmission::default().map_url,
        )
        .unwrap()
}

/// Compose the lab's manager opens after a connection's PlayerState, on
/// consecutive channels from the first manager channel.
fn compose_lab_managers(
    profile: &ReleaseProfile,
    cache: &mut icarus_bevy::experimental::session_open::NetGuidCache,
    exports: &mut icarus_bevy::experimental::session_open::ConnectionExports,
) -> Vec<icarus_bevy::experimental::session_open::ComposedActorOpen> {
    use icarus_bevy::experimental::{archive::ByteOrder, manager_open::compose_manager_open};
    lab_manager_plans(profile)
        .into_iter()
        .zip(network::MANAGER_FIRST_CHANNEL..)
        .map(|((slot, plan), channel)| {
            compose_manager_open(
                cache,
                exports,
                &plan,
                slot.key(),
                channel,
                ByteOrder::Little,
            )
            .unwrap()
        })
        .collect()
}

#[test]
fn pinned_join_is_answered_with_the_composed_player_controller_open() {
    use icarus_bevy::experimental::{
        actor_channel::{
            ActorChannelCodec, ActorChannelLimits, PackageMapState,
            parse_player_controller_open_bunch,
        },
        archive::ByteOrder,
        packet::{Bunch, read_packet},
        peer_lab::PeerLabAdmission,
        session_open::{
            ConnectionExports, NetGuidCache, PLAYER_CONTROLLER_CHANNEL_INDEX,
            compose_player_controller_open,
        },
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    let (datagrams, _) = with_server(&mut app, move || {
        [join_pinned(address, pinned), join_pinned(address, pinned)]
    });
    let counts = counts(&app);
    assert_eq!(
        (counts.joins_succeeded, counts.player_controller_opens_sent),
        (2, 2)
    );
    assert_eq!(
        app.world()
            .resource::<PeerLab>()
            .stats()
            .player_controller_open_errors,
        0
    );

    // The same plan composed independently, for both connections in order.
    let plan = profile
        .player_controller_open_plan(PeerLabAdmission::default().map_url, network::SPAWN_LOCATION)
        .unwrap()
        .unwrap();
    let mut cache = NetGuidCache::new();
    cache.register_level(&plan.profile.level);
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    for (index, datagram) in datagrams.iter().enumerate() {
        let mut exports = ConnectionExports::new();
        let expected =
            compose_player_controller_open(&mut cache, &mut exports, &plan, 0, ByteOrder::Little)
                .unwrap();
        // The lab then opens the pawn (17 GUIDs per connection), the
        // GameState (4 GUIDs and its 3 managers', once) and the managers (5
        // component GUIDs, once).
        compose_lab_pawn(
            &profile,
            &mut cache,
            &mut exports,
            index as u32 + 1,
            &expected.guids,
        );
        compose_lab_game_state(&profile, &mut cache, &mut exports, 0.0, None);
        compose_lab_managers(&profile, &mut cache, &mut exports);
        // Each connection gets its own dynamic GUIDs: actor 2, then 78.
        assert_eq!(expected.guids.actor, 2 + 76 * index as u32);
        let packet = read_packet(datagram, &to_client).unwrap();
        let [exports, body] = packet.bunches.as_slice() else {
            panic!("the open travels as exports plus body");
        };
        for part in [exports, body] {
            assert_eq!(part.header.channel_index, PLAYER_CONTROLLER_CHANNEL_INDEX);
            assert!(part.header.reliable && part.header.partial);
        }
        assert!(exports.header.open && exports.header.has_package_map_exports);
        assert!(body.header.partial_final && !body.header.has_package_map_exports);
        assert_eq!(exports.payload, expected.exports);
        assert_eq!(body.payload, expected.bunch.payload);

        // Each connection receives the static paths in full and resolves them.
        let mut map = PackageMapState::new();
        map.consume_export_prefix(&mut exports.payload.reader(), &codec)
            .unwrap();
        assert_eq!(
            map.resolve_full_path(expected.guids.archetype).as_deref(),
            Some(
                "/Game/BP/Player/BP_IcarusPlayerControllerSurvival.Default__BP_IcarusPlayerControllerSurvival_C"
            )
        );
        let whole = Bunch {
            header: expected.bunch.header.clone(),
            payload: body.payload.clone(),
        };
        let parsed = parse_player_controller_open_bunch(&whole, &codec).unwrap();
        assert_eq!(parsed.net_player_index, 0);
        assert_eq!(parsed.blocks.len(), 7, "actor block plus six components");
    }
}

#[test]
fn pinned_probe_sends_begin_player_initialisation_on_actor_channel() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits},
        archive::ByteOrder,
        packet::{BitWriter, Payload},
        rep_rpc::{
            BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND, FieldHeader,
            SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX,
        },
        session_open::PLAYER_CONTROLLER_CHANNEL_INDEX,
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    let (mut client, _) = with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 1);
        let mut parameter = BitWriter::new();
        parameter.write_bit(true);
        parameter.write_bytes(&3_i32.to_le_bytes());
        let (_, packet_id) = client
            .send_actor_rpc(
                PLAYER_CONTROLLER_CHANNEL_INDEX,
                &FieldHeader {
                    index: SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX,
                    payload: Payload::from_writer(parameter),
                },
                BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND,
                &ActorChannelCodec {
                    engine_net_version: profile.engine_network_version,
                    exports_enabled: false,
                    has_level: true,
                    order: ByteOrder::Little,
                    limits: ActorChannelLimits::default(),
                },
            )
            .unwrap();
        let replies = client.collect(Duration::from_secs(3), 32).unwrap();
        assert!(replies.acked.contains(&packet_id));
        client
    });
    let snapshot = counts(&app);
    assert_eq!(
        (snapshot.joined, snapshot.initialisation_slots_recorded),
        (1, 1)
    );
    assert_eq!(snapshot.initialisation_calls_ignored, 0);
    with_server(&mut app, move || {
        client.keepalive().unwrap();
    });
    assert_eq!(counts(&app).joined, 1);
}

#[test]
fn teardown_sends_host_closed_failure_then_control_close() {
    use icarus_bevy::experimental::{
        packet::read_packet,
        peer_lab::{CLOSE_REASON_DESTROYED, HOST_CLOSED_CONNECTION_MESSAGE},
    };
    let (mut app, address) = server_app(&enabled(0));
    // One joined session and one that only completed the handshake.
    let ((mut joined, mut silent), _) =
        with_server(&mut app, move || (join(address), connect(address)));
    let counts = network::teardown(app.world_mut()).unwrap();
    assert_eq!(counts.active_peers, 0);
    assert_eq!(counts.closed_by_shutdown, 2);
    // Both get the Failure; only the joined one delivered a reliable bunch,
    // so only it gets the control close.
    assert_eq!(
        (counts.shutdown_failures_sent, counts.shutdown_closes_sent),
        (2, 1)
    );

    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let collected = joined.collect(Duration::from_secs(2), 2).unwrap();
    assert_eq!(collected.replies.len(), 2);
    let messages: Vec<_> = collected.messages().map(failure_text).collect();
    assert_eq!(messages, [HOST_CLOSED_CONNECTION_MESSAGE]);
    let close = read_packet(&collected.replies[1].bytes, &to_client).unwrap();
    let [bunch] = close.bunches.as_slice() else {
        panic!("one close bunch");
    };
    assert!(bunch.header.close && bunch.header.reliable);
    assert_eq!(bunch.header.channel_index, 0);
    assert_eq!(bunch.header.close_reason, Some(CLOSE_REASON_DESTROYED));

    let collected = silent.collect(Duration::from_millis(500), 2).unwrap();
    let messages: Vec<_> = collected.messages().map(failure_text).collect();
    assert_eq!(messages, [HOST_CLOSED_CONNECTION_MESSAGE]);
    assert_eq!(collected.replies.len(), 1);
    // Idempotent: a repeated teardown sends nothing more.
    assert_eq!(network::teardown(app.world_mut()).unwrap(), counts);
}

/// The world time the lab wrote into a GameState open body (handle 19).
fn sent_world_time(
    profile: &ReleaseProfile,
    body: &icarus_bevy::experimental::packet::Payload,
) -> f32 {
    use icarus_bevy::experimental::{game_state_open::handle, rep_layout::RepValue};
    let RepValue::Float(bits) = sent_game_state_value(profile, body, handle::WORLD_TIME_SECONDS)
    else {
        panic!("world time is a float");
    };
    f32::from_bits(bits)
}

/// The value a sent GameState open body carries for `wanted`.
fn sent_game_state_value(
    profile: &ReleaseProfile,
    body: &icarus_bevy::experimental::packet::Payload,
    wanted: u32,
) -> icarus_bevy::experimental::rep_layout::RepValue {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
        archive::ByteOrder,
        rep_layout::{RepLayoutCodec, RepLayoutLimits, read_rep_properties},
    };
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let open = read_actor_bunch_body(&mut body.reader(), true, &codec).unwrap();
    let plan = profile
        .game_state_open_plan(
            icarus_bevy::experimental::peer_lab::PeerLabAdmission::default().map_url,
        )
        .unwrap()
        .unwrap();
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let stream = read_rep_properties(
        &mut open.blocks[0].payload.reader(),
        &plan.layout,
        &rep_codec,
    )
    .unwrap();
    stream
        .entries
        .into_iter()
        .find(|entry| entry.handle == wanted)
        .unwrap()
        .value
}

#[test]
fn pinned_joins_open_the_game_state_then_each_player_state() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
        archive::ByteOrder,
        control_messages::{ArchiveText, NetIdType},
        game_state_open::GAME_STATE_CHANNEL_INDEX,
        packet::read_packet,
        pawn_open::PAWN_CHANNEL_INDEX,
        peer_lab::{FIRST_PLAYER_ID, PeerLabAdmission},
        session_open::{
            ConnectionExports, NetGuidCache, PLAYER_STATE_CHANNEL_INDEX, PlayerStateOpenState,
            compose_player_controller_open, compose_player_state_open, replicated_unique_net_id,
        },
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    let (replies, _) = with_server(&mut app, move || {
        [
            join_pinned_replies(address, pinned, 8),
            join_pinned_replies(address, pinned, 8),
        ]
    });
    let stats = app.world().resource::<PeerLab>().stats().clone();
    assert_eq!(
        (
            stats.player_state_opens_sent,
            stats.player_state_open_errors
        ),
        (2, 0)
    );

    assert_eq!(
        (stats.game_state_opens_sent, stats.game_state_open_errors),
        (2, 0)
    );
    assert_eq!(
        (stats.manager_opens_sent, stats.manager_open_errors),
        (6, 0)
    );

    // Independent composition in the lab's order: each player's
    // PlayerController open, the GameState, then its PlayerState open.
    let admission = PeerLabAdmission::default();
    let controller = profile
        .player_controller_open_plan(admission.map_url, network::SPAWN_LOCATION)
        .unwrap()
        .unwrap();
    let state_plan = profile
        .player_state_open_plan(admission.map_url)
        .unwrap()
        .unwrap();
    let mut cache = NetGuidCache::new();
    cache.register_level(&controller.profile.level);
    let ControlMessage::Login { unique_net_id, .. } = login() else {
        unreachable!()
    };
    let unique_id = replicated_unique_net_id(&unique_net_id, admission.indexed_subsystems);
    assert_eq!(unique_id.kind, NetIdType::Indexed(3), "STEAM by index");
    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    for (index, datagrams) in replies.iter().enumerate() {
        assert_eq!(
            datagrams.len(),
            8,
            "controller, pawn, possession properties, game state, player state, three managers"
        );
        let mut exports = ConnectionExports::new();
        let controller_open = compose_player_controller_open(
            &mut cache,
            &mut exports,
            &controller,
            0,
            ByteOrder::Little,
        )
        .unwrap();
        let pawn = compose_lab_pawn(
            &profile,
            &mut cache,
            &mut exports,
            index as u32 + 1,
            &controller_open.guids,
        );
        let packet = read_packet(&datagrams[1], &to_client).unwrap();
        let [pawn_exports, pawn_body] = packet.bunches.as_slice() else {
            panic!("the pawn open travels as exports plus body");
        };
        assert_eq!(pawn_body.header.channel_index, PAWN_CHANNEL_INDEX);
        assert_eq!(Some(&pawn_exports.payload), pawn.exports.as_ref());
        assert_eq!(pawn_body.payload, pawn.bunch.payload);
        // Then the controller possession properties naming that pawn (on by
        // default, F-1074), bit for bit.
        let packet = read_packet(&datagrams[2], &to_client).unwrap();
        let [possession] = packet.bunches.as_slice() else {
            panic!("the possession properties travel as one bunch");
        };
        assert_eq!(
            possession.header.channel_index, controller.channel_index,
            "on the controller channel"
        );
        assert!(possession.header.reliable && !possession.header.open);
        let pawn_guid = cache
            .actor_guid(icarus_bevy::experimental::peer_lab::pawn_key(
                index as u32 + 1,
            ))
            .unwrap();
        let possession_codec = icarus_bevy::experimental::rep_layout::RepLayoutCodec {
            actor: ActorChannelCodec {
                engine_net_version: profile.engine_network_version,
                exports_enabled: false,
                has_level: true,
                order: ByteOrder::Little,
                limits: ActorChannelLimits::default(),
            },
            checksums: false,
            limits: Default::default(),
        };
        assert_eq!(
            possession.payload,
            icarus_bevy::experimental::session_open::compose_controller_possession_update(
                pawn_guid,
                &controller.actor_layout,
                &possession_codec,
            )
            .unwrap()
        );
        // The GameState carries the lab's world time; compose with the sent
        // value and compare everything else bit for bit.
        let packet = read_packet(&datagrams[3], &to_client).unwrap();
        let [game_exports, game_body] = packet.bunches.as_slice() else {
            panic!("the GameState open travels as exports plus body");
        };
        assert_eq!(game_body.header.channel_index, GAME_STATE_CHANNEL_INDEX);
        let world_time = sent_world_time(&profile, &game_body.payload);
        let rich_presence = sent_game_state_value(
            &profile,
            &game_body.payload,
            icarus_bevy::experimental::game_state_open::handle::RICH_PRESENCE_GUID,
        );
        let game_state = compose_lab_game_state(
            &profile,
            &mut cache,
            &mut exports,
            world_time,
            Some(rich_presence),
        );
        assert_eq!(Some(&game_exports.payload), game_state.exports.as_ref());
        assert_eq!(game_body.payload, game_state.bunch.payload);
        // One GameState: the same actor GUID on every connection.
        let codec = ActorChannelCodec {
            engine_net_version: profile.engine_network_version,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: ActorChannelLimits::default(),
        };
        let spawn = read_actor_bunch_body(&mut game_body.payload.reader(), true, &codec)
            .unwrap()
            .spawn
            .unwrap();
        assert_eq!(spawn.actor.guid, 54, "after the first pawn's 20..52");
        let state = PlayerStateOpenState {
            player_state: controller_open.guids.player_state,
            owner: controller_open.guids.actor,
            player_id: FIRST_PLAYER_ID + index as i32,
            unique_id: unique_id.clone(),
            player_name: ArchiveText::text(NAME_SENTINEL).unwrap(),
            // Each session closes before the next joins, so each joins with
            // no other player and is host (F-913).
            is_host: true,
        };
        let expected = compose_player_state_open(
            &mut cache,
            &mut exports,
            &state_plan,
            &state,
            ByteOrder::Little,
        )
        .unwrap();
        let packet = read_packet(&datagrams[4], &to_client).unwrap();
        let [state_exports, body] = packet.bunches.as_slice() else {
            panic!("the PlayerState open travels as exports plus body");
        };
        assert_eq!(body.header.channel_index, PLAYER_STATE_CHANNEL_INDEX);
        assert!(state_exports.header.open && state_exports.header.has_package_map_exports);
        assert_eq!(Some(&state_exports.payload), expected.exports.as_ref());
        assert_eq!(body.payload, expected.bunch.payload);
        // Then the GameState's managers on the next channels (F-859), the
        // same actors on every connection.
        let managers = compose_lab_managers(&profile, &mut cache, &mut exports);
        for ((manager, datagram), channel) in managers
            .iter()
            .zip(&datagrams[5..])
            .zip(network::MANAGER_FIRST_CHANNEL..)
        {
            let packet = read_packet(datagram, &to_client).unwrap();
            let [manager_exports, manager_body] = packet.bunches.as_slice() else {
                panic!("a manager open travels as exports plus body");
            };
            assert_eq!(manager_body.header.channel_index, channel);
            assert_eq!(Some(&manager_exports.payload), manager.exports.as_ref());
            assert_eq!(manager_body.payload, manager.bunch.payload);
        }
    }
}

#[test]
fn replication_selections_open_archetyped_actors_on_free_channels() {
    use icarus_bevy::{
        experimental::{
            actor_channel::{
                ActorChannelCodec, ActorChannelLimits, PackageMapState, read_actor_bunch_body,
            },
            archive::ByteOrder,
            packet::read_packet,
            peer_lab::PeerLabAdmission,
            rep_layout::{
                MovementLevel, RepLayoutCodec, RepLayoutLimits, RepValue, RotationLevel,
                actor_rep_layout, read_rep_properties,
            },
            session_open::{PathSegment, map_level_chain},
        },
        replication::{NetActor, NetParameters, ReplicationPlugin},
        session_replication::{
            NetArchetype, NetMotion, SessionReplication, SessionReplicationPlugin,
        },
        simulation::{DomainId, Position},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    let level = map_level_chain(PeerLabAdmission::default().map_url).unwrap();
    app.add_plugins((ReplicationPlugin::default(), SessionReplicationPlugin))
        .insert_resource(
            SessionReplication::new(
                level,
                profile.engine_network_version,
                2,
                network::SPAWN_LOCATION,
            )
            .unwrap(),
        );
    // Authored identifiers only: two actors with an archetype (one beyond the
    // default cull distance, yet force-relevant on the connection's first
    // processed frame, F-772) and one without.
    let archetype = vec![
        PathSegment::new("Default__LabCrate_C", 0x1234_5678, false),
        PathSegment::new("/Game/Lab/LabCrate", 0, false),
    ];
    for (id, location, archetyped) in [
        (42, [100.0, 0.0, 0.0], true),
        (43, [200.0, 0.0, 0.0], false),
        (44, [20_000.0, 0.0, 0.0], true),
    ] {
        let mut entity = app.world_mut().spawn((
            NetActor {
                id: DomainId(id),
                params: NetParameters::default(),
            },
            Position(location),
        ));
        if archetyped {
            entity.insert(NetArchetype {
                archetype: archetype.clone(),
                replicate_movement: false,
            });
        }
        if id == 42 {
            // Spawn motion is independent of bReplicateMovement. This actor
            // still carries only roles and emits no movement updates.
            entity.insert(NetMotion {
                rotation_degrees: [1.0, 90.0, -45.0],
                linear_velocity: [5.25, 0.0, -8.25],
            });
        }
    }
    // Two sessions in turn: each gets both actors, under the same GUIDs.
    let ([replies, later], _) = with_server(&mut app, move || {
        [
            join_pinned_replies(address, pinned, 10),
            join_pinned_replies(address, pinned, 10),
        ]
    });
    let stats = app.world().resource::<PeerLab>().stats().clone();
    assert_eq!((stats.actor_opens_sent, stats.actor_open_errors), (4, 0));
    assert_eq!(stats.actor_updates_sent, 0);
    assert_eq!(
        replies.len(),
        10,
        "controller, pawn, possession properties, game state, player state, three managers, then two actors"
    );
    assert_eq!(later.len(), 10);

    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    // Channels 2 to 5 hold the PlayerController, pawn, GameState and
    // PlayerState, 6 to 8 the managers (F-859);
    // the actors take the next free ones. The second open exports the same
    // archetype again unless the client acked the first one's packet in
    // between (F-796).
    let packet = read_packet(&replies[8], &to_client).unwrap();
    let [exports, body] = packet.bunches.as_slice() else {
        panic!("the actor open travels as exports plus body");
    };
    assert_eq!(body.header.channel_index, 9);
    let second = read_packet(&replies[9], &to_client).unwrap();
    let second_body = second.bunches.last().unwrap();
    assert_eq!(second_body.header.channel_index, 10);
    match second.bunches.as_slice() {
        [_] => {}
        [again, _] => assert!(again.header.has_package_map_exports),
        other => panic!("{} bunches in the second open", other.len()),
    }
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let mut map = PackageMapState::new();
    let decoded = map
        .consume_export_prefix(&mut exports.payload.reader(), &codec)
        .unwrap();
    assert_eq!(
        map.resolve_full_path(decoded[0].guid).as_deref(),
        Some("/Game/Lab/LabCrate.Default__LabCrate_C")
    );
    let open = read_actor_bunch_body(&mut body.payload.reader(), true, &codec).unwrap();
    let spawn = open.spawn.unwrap();
    // The first connection's controller took dynamic GUIDs 2..18, its pawn
    // 20..52, the GameState 54..60, its managers 62..66 and their
    // components 68..76.
    assert_eq!(spawn.actor.guid, 78);
    let dynamic = spawn.dynamic.unwrap();
    assert!(dynamic.location.is_some());
    let rotation = dynamic.rotation.unwrap().degrees();
    assert!((rotation[0] - 1.0).abs() < 360.0 / 65536.0);
    assert_eq!(rotation[1..], [90.0, 315.0]);
    let velocity = dynamic.velocity.unwrap().decode();
    assert!((velocity[0] - 5.3).abs() < 0.0001);
    assert!((velocity[2] + 8.2).abs() < 0.0001);
    // One actor block with the captured world-actor roles (F-791).
    let [roles] = open.blocks.as_slice() else {
        panic!("one role block");
    };
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let layout = actor_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let stream = read_rep_properties(&mut roles.payload.reader(), &layout, &rep_codec).unwrap();
    let [remote_role, role] = stream.entries.as_slice() else {
        panic!("two role entries");
    };
    assert_eq!((remote_role.handle, role.handle), (5, 14));
    assert!(matches!(remote_role.value, RepValue::Byte(1)));
    assert!(matches!(role.value, RepValue::Byte(3)));
    let actor_guids = |datagrams: &[Vec<u8>]| -> Vec<u32> {
        let mut guids: Vec<u32> = datagrams[8..]
            .iter()
            .map(|datagram| {
                let packet = read_packet(datagram, &to_client).unwrap();
                let body = packet.bunches.last().unwrap();
                read_actor_bunch_body(&mut body.payload.reader(), true, &codec)
                    .unwrap()
                    .spawn
                    .unwrap()
                    .actor
                    .guid
            })
            .collect();
        guids.sort_unstable();
        guids
    };
    assert_eq!(actor_guids(&replies), [78, 80]);
    assert_eq!(actor_guids(&later), [78, 80], "driver-wide GUIDs");
}

#[test]
fn replication_closes_actors_that_stop_being_relevant() {
    use icarus_bevy::{
        experimental::{
            packet::read_packet,
            peer_lab::PeerLabAdmission,
            session_open::{PathSegment, map_level_chain},
        },
        replication::{NetActor, NetParameters, ReplicationConfig, ReplicationPlugin},
        session_replication::{NetArchetype, SessionReplication, SessionReplicationPlugin},
        simulation::{DomainId, Position},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    // A short authored relevancy timeout past the 1 s re-check window: the
    // near actor is re-checked and refreshed, the far one (only forced on the
    // first frame, F-772) closes once the timeout passes (F-749, F-788).
    app.add_plugins((
        ReplicationPlugin {
            config: ReplicationConfig {
                relevant_timeout_seconds: 1.5,
                ..ReplicationConfig::default()
            },
        },
        SessionReplicationPlugin,
    ))
    .insert_resource(
        SessionReplication::new(
            map_level_chain(PeerLabAdmission::default().map_url).unwrap(),
            profile.engine_network_version,
            2,
            network::SPAWN_LOCATION,
        )
        .unwrap(),
    );
    let archetype = vec![
        PathSegment::new("Default__LabCrate_C", 0x1234_5678, false),
        PathSegment::new("/Game/Lab/LabCrate", 0, false),
    ];
    for (id, location) in [(42, [100.0, 0.0, 0.0]), (44, [20_000.0, 0.0, 0.0])] {
        app.world_mut().spawn((
            NetActor {
                id: DomainId(id),
                params: NetParameters::default(),
            },
            Position(location),
            NetArchetype {
                archetype: archetype.clone(),
                replicate_movement: false,
            },
        ));
    }
    let (replies, _) = with_server(&mut app, move || {
        let mut client = connect(address);
        let report = client.hello(pinned, "").unwrap();
        assert!(report.hello_acked);
        client.send_control(&[login()], false).unwrap();
        client.collect(Duration::from_secs(3), 1).unwrap();
        client.send_control(&[ControlMessage::Join], false).unwrap();
        // Keep the session alive and acknowledged for 3 s, past the far
        // actor's relevancy timeout.
        let mut replies = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let collected = client.collect(Duration::from_millis(200), 64).unwrap();
            replies.extend(collected.replies.into_iter().map(|reply| reply.bytes));
            client.keepalive().unwrap();
        }
        client.close().unwrap();
        replies
    });
    let stats = app.world().resource::<PeerLab>().stats().clone();
    assert_eq!((stats.actor_opens_sent, stats.actor_closes_sent), (2, 1));
    assert_eq!(stats.actor_close_errors, 0);
    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let closes: Vec<_> = replies
        .iter()
        .flat_map(|datagram| read_packet(datagram, &to_client).unwrap().bunches)
        .filter(|bunch| bunch.header.close)
        .collect();
    let [close] = closes.as_slice() else {
        panic!("one actor channel close");
    };
    assert!(close.header.reliable && close.header.channel_index >= 4);
    assert_eq!(close.header.close_reason, Some(3), "no longer relevant");
}

#[test]
fn replicated_authored_flags_and_movement_open_and_update_together() {
    use bevy::prelude::{FixedUpdate, Query, Res};
    use icarus_bevy::{
        experimental::{
            actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
            archive::ByteOrder,
            packet::read_packet,
            peer_lab::PeerLabAdmission,
            rep_layout::{
                MovementLevel, RepLayoutCodec, RepLayoutLimits, RepValue, RotationLevel,
                actor_rep_layout, read_rep_properties,
            },
            session_open::{PathSegment, map_level_chain},
        },
        replication::{NetActor, NetActorFlags, NetParameters, ReplicationPlugin, ReplicationSet},
        session_replication::{NetArchetype, SessionReplication, SessionReplicationPlugin},
        simulation::{DomainId, Position},
    };
    /// Authored producer runs before selection; hiding keeps its colliding root.
    fn mover(time: Res<bevy::time::Time>, mut actors: Query<(&mut Position, &mut NetActorFlags)>) {
        if time.elapsed_secs() > 1.0 {
            for (mut position, mut flags) in &mut actors {
                position.0 = [500.0, -20.0, 30.0];
                *flags = NetActorFlags {
                    hidden: false,
                    can_be_damaged: true,
                };
            }
        }
    }
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    app.add_plugins((ReplicationPlugin::default(), SessionReplicationPlugin))
        .add_systems(FixedUpdate, mover.before(ReplicationSet))
        .insert_resource(
            SessionReplication::new(
                map_level_chain(PeerLabAdmission::default().map_url).unwrap(),
                profile.engine_network_version,
                2,
                network::SPAWN_LOCATION,
            )
            .unwrap(),
        );
    app.world_mut().spawn((
        NetActor {
            id: DomainId(42),
            params: NetParameters::default(),
        },
        Position([100.0, 0.0, 0.0]),
        NetActorFlags {
            hidden: true,
            can_be_damaged: false,
        },
        NetArchetype {
            archetype: vec![
                PathSegment::new("Default__LabCart_C", 0x0cab_0cab, false),
                PathSegment::new("/Game/Lab/LabCart", 0, false),
            ],
            replicate_movement: true,
        },
    ));
    let (replies, _) = with_server(&mut app, move || {
        let mut client = connect(address);
        assert!(client.hello(pinned, "").unwrap().hello_acked);
        client.send_control(&[login()], false).unwrap();
        client.collect(Duration::from_secs(3), 1).unwrap();
        client.send_control(&[ControlMessage::Join], false).unwrap();
        // Keep the session acknowledged for 2.5 s, past the move.
        let mut replies = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(2_500);
        while Instant::now() < deadline {
            let collected = client.collect(Duration::from_millis(200), 64).unwrap();
            replies.extend(collected.replies.into_iter().map(|reply| reply.bytes));
            client.keepalive().unwrap();
        }
        client.close().unwrap();
        replies
    });
    let stats = app.world().resource::<PeerLab>().stats().clone();
    assert_eq!((stats.actor_opens_sent, stats.actor_updates_sent), (1, 1));
    assert_eq!(stats.actor_update_errors, 0);
    assert_eq!(
        app.world().resource::<SessionReplication>().movement_errors,
        0
    );

    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let layout = actor_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let bunches: Vec<_> = replies
        .iter()
        .flat_map(|datagram| read_packet(datagram, &to_client).unwrap().bunches)
        // Past the managers' channels 6..8 (F-859).
        .filter(|bunch| bunch.header.channel_index == 9)
        .collect();
    let location_of = |payload: &icarus_bevy::experimental::packet::Payload, open: bool| {
        let body = read_actor_bunch_body(&mut payload.reader(), open, &codec).unwrap();
        let stream =
            read_rep_properties(&mut body.blocks[0].payload.reader(), &layout, &rep_codec).unwrap();
        stream
            .entries
            .iter()
            .find_map(|entry| match &entry.value {
                RepValue::Movement(movement) => Some((entry.handle, movement.location.unbiased())),
                _ => None,
            })
            .unwrap()
    };
    // The open (its body part) carries the resting movement at the start.
    let open = bunches
        .iter()
        .find(|bunch| bunch.header.partial_final)
        .unwrap();
    assert_eq!(location_of(&open.payload, true), (6, [100, 0, 0]));
    // Then one unreliable update with the new location.
    let updates: Vec<_> = bunches
        .iter()
        .filter(|bunch| !bunch.header.reliable)
        .collect();
    let [update] = updates.as_slice() else {
        panic!("one movement update, got {}", updates.len());
    };
    assert!(!update.header.open && update.header.channel_name.is_none());
    assert_eq!(location_of(&update.payload, false), (6, [500, -20, 30]));
    for (bunch, is_open, expected) in [(open, true, [true, false]), (*update, false, [false, true])]
    {
        let body = read_actor_bunch_body(&mut bunch.payload.reader(), is_open, &codec).unwrap();
        let stream =
            read_rep_properties(&mut body.blocks[0].payload.reader(), &layout, &rep_codec).unwrap();
        for (handle, value) in [1, 4].into_iter().zip(expected) {
            assert_eq!(
                stream
                    .entries
                    .iter()
                    .find(|entry| entry.handle == handle)
                    .unwrap()
                    .value,
                RepValue::Bool(value)
            );
        }
    }
    assert_eq!(
        stats.actor_closes_sent, 0,
        "hiding alone keeps spatial relevance"
    );
}

/// A joined probe session held for three seconds keeps receiving GameState
/// updates: the world time every 0.1 s, never decreasing, every block
/// decoding (real binary, authored probe on loopback).
#[test]
fn a_held_session_receives_steady_game_state_updates() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, run_hold};
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let summary = run_hold(&HoldConfig {
        server: address,
        network_version: profile.pin.network_checksum,
        engine_net_version: profile.engine_network_version,
        duration: Duration::from_secs(3),
        step_timeout: Duration::from_secs(3),
    })
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert!(summary.joined);
    assert_eq!(summary.decode_errors, 0);
    assert!(summary.world_time_updates >= 10, "{summary:?}");
    assert_eq!(summary.world_time_regressions, 0);
    assert_eq!(summary.level_time_regressions, 0);
    assert_eq!(summary.time_of_day_regressions, 0);
    // Out-of-range parameters fail before any socket is opened.
    for (duration, step_timeout) in [
        (Duration::ZERO, Duration::from_secs(1)),
        (Duration::from_secs(73 * 3600), Duration::from_secs(1)),
        (Duration::from_secs(3), Duration::ZERO),
    ] {
        assert!(
            run_hold(&HoldConfig {
                server: address,
                network_version: profile.pin.network_checksum,
                engine_net_version: profile.engine_network_version,
                duration,
                step_timeout,
            })
            .is_err()
        );
    }
    // Generous for loaded runners: the world time alone is due every 0.1 s.
    assert!(summary.max_update_gap_ms < 1_000, "{summary:?}");
    assert_eq!(summary.ended_by_error, None);
}

/// A server that disappears mid-hold ends the hold early with the socket
/// error's kind, keeping what arrived before it.
#[test]
fn a_hold_keeps_its_summary_when_the_server_goes_away() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, run_hold};
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pid = server.child.id().to_string();
    let killer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1_500));
        Command::new("kill").args(["-KILL", &pid]).status().unwrap();
    });
    let started = Instant::now();
    let summary = run_hold(&HoldConfig {
        server: address,
        network_version: profile.pin.network_checksum,
        engine_net_version: profile.engine_network_version,
        duration: Duration::from_secs(20),
        step_timeout: Duration::from_secs(3),
    })
    .unwrap();
    killer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(15), "{summary:?}");
    assert!(
        summary.joined && summary.game_state_updates > 0,
        "{summary:?}"
    );
    assert_eq!(
        summary.ended_by_error.as_deref(),
        Some("ConnectionRefused"),
        "{summary:?}"
    );
}

/// Without a release profile the server opens no actors after Join: the
/// hold reports no join, no updates and its whole length as the gap.
#[test]
fn a_hold_without_actor_opens_reports_no_join_and_the_whole_gap() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, run_hold};
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let summary = run_hold(&HoldConfig {
        server: address,
        network_version: 0,
        engine_net_version: ReleaseProfile::load(&release_toml())
            .unwrap()
            .engine_network_version,
        duration: Duration::from_secs(2),
        step_timeout: Duration::from_secs(3),
    })
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert!(!summary.joined && !summary.refused, "{summary:?}");
    assert_eq!(summary.game_state_updates, 0);
    assert!(summary.max_update_gap_ms >= 1_900, "{summary:?}");
}

/// Four probe sessions held at once each join on their own socket and
/// identity, receive steady GameState updates without regressions and see
/// the `NetworkingStatus` list all four players.
#[test]
fn concurrent_held_sessions_each_receive_updates_and_see_every_player() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, MultiHoldConfig, run_holds};
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let summary = run_holds(&MultiHoldConfig {
        hold: HoldConfig {
            server: address,
            network_version: profile.pin.network_checksum,
            engine_net_version: profile.engine_network_version,
            duration: Duration::from_secs(3),
            step_timeout: Duration::from_secs(3),
        },
        sessions: 4,
    })
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert_eq!(summary.sessions_requested, 4);
    assert_eq!(summary.sessions.len(), 4);
    assert_eq!(
        (summary.joined, summary.refused, summary.failed),
        (4, 0, 0),
        "{summary:?}"
    );
    assert_eq!(summary.decode_errors, 0, "{summary:?}");
    assert_eq!(summary.regressions, 0, "{summary:?}");
    assert!(summary.errors_by_kind.is_empty(), "{summary:?}");
    assert!(summary.min_game_state_updates.unwrap() >= 10, "{summary:?}");
    // Generous for loaded runners: the world time alone is due every 0.1 s.
    assert!(summary.max_update_gap_ms.unwrap() < 1_000, "{summary:?}");
    for session in &summary.sessions {
        assert!(session.hold.world_time_updates >= 10, "{session:?}");
        assert_eq!(session.max_listed_players, Some(4), "{session:?}");
    }
    let shared_ms = summary.shared_held_ms.unwrap();
    assert_eq!(
        serde_json::to_value(&summary).unwrap()["shared_held_ms"],
        shared_ms
    );
    assert!(shared_ms > 0, "{summary:?}");
    assert!(shared_ms <= summary.wall_ms, "{summary:?}");
    assert!(
        summary
            .sessions
            .iter()
            .all(|session| shared_ms <= session.hold.held_ms),
        "{summary:?}"
    );
    let total: u64 = summary
        .sessions
        .iter()
        .map(|session| session.hold.game_state_updates)
        .sum();
    assert_eq!(summary.game_state_updates, total);
    // Counts only: no synthetic name reaches the summary.
    let printed = serde_json::to_string(&summary).unwrap();
    assert!(!printed.contains("HoldProbe"), "{printed}");
}

#[test]
fn server_closed_control_channel_invalidates_the_shared_hold() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, MultiHoldConfig, run_holds};
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str("begin_timeout_seconds = 5\n");
    fs::write(&config, settings).unwrap();
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    // The hold probe sends Join and receives updates but never sends Begin.
    let summary = run_holds(&MultiHoldConfig {
        sessions: 1,
        hold: HoldConfig {
            server: address,
            network_version: profile.pin.network_checksum,
            engine_net_version: profile.engine_network_version,
            duration: Duration::from_secs(7),
            step_timeout: Duration::from_secs(3),
        },
    })
    .unwrap();
    server.wait_for("server closed the joined peer awaiting Begin", |record| {
        record["event"] == "status" && record["sessions"]["closed_awaiting_begin"] == 1
    });
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert_eq!(summary.joined, 1, "{summary:?}");
    assert!(summary.game_state_updates > 0, "{summary:?}");
    assert_eq!(summary.shared_held_ms, None, "{summary:?}");
}

/// Sessions beyond `max_players` are refused at Login and reported as
/// refused; the admitted ones hold and see only themselves listed.
#[test]
fn concurrent_held_sessions_beyond_the_player_limit_are_refused() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, MultiHoldConfig, run_holds};
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    let profile_path = toml::Value::String(release_toml().display().to_string());
    fs::write(
        &config,
        format!(
            "status_interval_seconds = 1\n[network]\nenabled = true\nport = 0\nmax_players = 2\nrelease_profile = {profile_path}\n"
        ),
    )
    .unwrap();
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, listening) = listening_address(&mut server);
    assert_eq!(listening["max_players"], 2);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let summary = run_holds(&MultiHoldConfig {
        hold: HoldConfig {
            server: address,
            network_version: profile.pin.network_checksum,
            engine_net_version: profile.engine_network_version,
            duration: Duration::from_secs(2),
            step_timeout: Duration::from_secs(3),
        },
        sessions: 4,
    })
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert_eq!(summary.shared_held_ms, None);
    assert_eq!(
        serde_json::to_value(&summary)
            .unwrap()
            .get("shared_held_ms"),
        Some(&Value::Null)
    );
    assert_eq!(
        (summary.joined, summary.refused, summary.failed),
        (2, 2, 0),
        "{summary:?}"
    );
    assert!(summary.errors_by_kind.is_empty(), "{summary:?}");
    assert_eq!(summary.regressions, 0, "{summary:?}");
    for session in &summary.sessions {
        assert_eq!(session.setup_error, None, "{session:?}");
        if session.hold.refused {
            assert!(!session.hold.joined, "{session:?}");
            assert_eq!(session.hold.game_state_updates, 0, "{session:?}");
        } else {
            assert!(session.hold.joined, "{session:?}");
            assert!(session.hold.game_state_updates > 0, "{session:?}");
            assert_eq!(session.max_listed_players, Some(2), "{session:?}");
        }
    }
}

/// A concurrent hold needs 1 to 64 sessions and the single hold's ranges;
/// out-of-range parameters fail before any socket is opened.
#[test]
fn concurrent_hold_session_counts_are_bounded() {
    use icarus_bevy::experimental::session_hold::{
        HoldConfig, MAX_HOLD, MAX_HOLD_SESSIONS, MultiHoldConfig, run_holds,
    };
    let hold = HoldConfig {
        // Nothing listens here; validation must fail first.
        server: "127.0.0.1:9".parse().unwrap(),
        network_version: 0,
        engine_net_version: 0,
        duration: Duration::from_secs(1),
        step_timeout: Duration::from_secs(1),
    };
    for sessions in [0, MAX_HOLD_SESSIONS + 1] {
        let error = run_holds(&MultiHoldConfig {
            hold: hold.clone(),
            sessions,
        })
        .unwrap_err();
        assert!(error.to_string().contains("sessions"), "{error}");
    }
    for duration in [Duration::ZERO, MAX_HOLD + Duration::from_secs(1)] {
        let error = run_holds(&MultiHoldConfig {
            hold: HoldConfig {
                duration,
                ..hold.clone()
            },
            sessions: 4,
        })
        .unwrap_err();
        assert!(error.to_string().contains("hold lasts"), "{error}");
    }
    // 72 hours after full admission fits, with the admission margin.
    assert_eq!(MAX_HOLD, Duration::from_secs(72 * 3600 + 120));
}

#[test]
fn concurrent_hold_progress_arrives_before_completion_and_preserves_counts() {
    use icarus_bevy::experimental::session_hold::{
        HoldConfig, MultiHoldConfig, run_holds_with_progress,
    };
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let started = Instant::now();
    let mut receipts = Vec::new();
    let summary = run_holds_with_progress(
        &MultiHoldConfig {
            hold: HoldConfig {
                server: address,
                network_version: profile.pin.network_checksum,
                engine_net_version: profile.engine_network_version,
                duration: Duration::from_secs(3),
                step_timeout: Duration::from_secs(3),
            },
            sessions: 4,
        },
        Duration::from_millis(300),
        |receipt| {
            assert!(started.elapsed() < Duration::from_secs(12));
            assert!(receipt.incomplete);
            assert!(receipt.completed < receipt.sessions_requested);
            assert_eq!(receipt.event, "session_hold_progress");
            let printed = serde_json::to_string(receipt).unwrap();
            for private in [
                "HoldProbe",
                "127.0.0.1",
                "sessions\":",
                "STEAM",
                "shared_held_ms",
            ] {
                assert!(!printed.contains(private), "{printed}");
            }
            receipts.push(receipt.clone());
            Ok(())
        },
    )
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert!(!receipts.is_empty());
    assert!(
        receipts
            .iter()
            .any(|receipt| receipt.joined == 4 && receipt.game_state_updates > 0)
    );
    for pair in receipts.windows(2) {
        assert!(pair[1].wall_ms >= pair[0].wall_ms);
        assert!(pair[1].joined >= pair[0].joined);
        assert!(pair[1].game_state_updates >= pair[0].game_state_updates);
        assert!(pair[1].decode_errors >= pair[0].decode_errors);
        assert!(pair[1].regressions >= pair[0].regressions);
    }
    let last = receipts.last().unwrap();
    assert!(summary.game_state_updates >= last.game_state_updates);
    assert!(summary.decode_errors >= last.decode_errors);
    assert!(summary.regressions >= last.regressions);
    assert!(summary.shared_held_ms.unwrap() > 0, "{summary:?}");
    assert_eq!(summary.joined, 4);
}

#[test]
fn hold_progress_includes_the_ongoing_gap_without_updates() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, run_hold_with_progress};
    let directory = tempfile::tempdir().unwrap();
    let config = server_config(directory.path());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let mut gaps = Vec::new();
    let summary = run_hold_with_progress(
        &HoldConfig {
            server: address,
            network_version: 0,
            engine_net_version: ReleaseProfile::load(&release_toml())
                .unwrap()
                .engine_network_version,
            duration: Duration::from_secs(3),
            step_timeout: Duration::from_secs(3),
        },
        Duration::from_millis(300),
        |receipt| {
            assert_eq!(receipt.game_state_updates, 0);
            if let Some(gap) = receipt.max_update_gap_ms {
                gaps.push(gap);
            }
            Ok(())
        },
    )
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert!(gaps.iter().any(|gap| *gap >= 1_000), "{gaps:?}");
    assert!(gaps.windows(2).all(|pair| pair[1] >= pair[0]));
    assert!(summary.max_update_gap_ms >= *gaps.last().unwrap());
}

#[test]
fn hold_progress_sink_failure_or_panic_cancels_long_holds() {
    use icarus_bevy::experimental::session_hold::{
        HoldConfig, MultiHoldConfig, run_holds_with_progress,
    };
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let holds = MultiHoldConfig {
        hold: HoldConfig {
            server: address,
            network_version: profile.pin.network_checksum,
            engine_net_version: profile.engine_network_version,
            duration: Duration::from_secs(60),
            step_timeout: Duration::from_secs(2),
        },
        sessions: 2,
    };
    for panic in [false, true] {
        let started = Instant::now();
        let result = std::panic::catch_unwind(|| {
            run_holds_with_progress(&holds, Duration::from_millis(500), |_| {
                if panic {
                    panic!("authored progress sink panic");
                }
                Err(
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "authored sink failure")
                        .into(),
                )
            })
        });
        assert!(started.elapsed() < Duration::from_secs(15));
        if panic {
            assert!(result.is_err());
        } else {
            let error = result.unwrap().unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::BrokenPipe
            );
        }
    }
    sigterm(&server);
    assert!(server.wait_exit().success());
}

#[test]
fn zero_hold_progress_interval_fails_before_opening_a_socket() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, run_hold_with_progress};
    let error = run_hold_with_progress(
        &HoldConfig {
            server: "127.0.0.1:9".parse().unwrap(),
            network_version: 0,
            engine_net_version: 0,
            duration: Duration::from_secs(1),
            step_timeout: Duration::from_secs(1),
        },
        Duration::ZERO,
        |_| panic!("invalid interval must not report progress"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("progress interval"), "{error}");
}

/// Past one bunch of player names the NetworkingStatus update goes out as
/// unreliable partial bunches on consecutive packets, and every one of 48
/// held sessions reassembles it and sees all 48 players listed.
#[test]
fn a_networking_status_over_one_bunch_reaches_every_held_session() {
    use icarus_bevy::experimental::session_hold::{HoldConfig, MultiHoldConfig, run_holds};
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    let profile_path = toml::Value::String(release_toml().display().to_string());
    fs::write(
        &config,
        format!(
            "status_interval_seconds = 1\n[network]\nenabled = true\nport = 0\nmax_players = 48\nrelease_profile = {profile_path}\n"
        ),
    )
    .unwrap();
    let state = directory.path().join("state");
    let mut server = spawn_run(&config, &state);
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let summary = run_holds(&MultiHoldConfig {
        hold: HoldConfig {
            server: address,
            network_version: profile.pin.network_checksum,
            engine_net_version: profile.engine_network_version,
            // Generous for loaded runners: the joins take well under a second.
            duration: Duration::from_secs(8),
            step_timeout: Duration::from_secs(5),
        },
        sessions: 48,
    })
    .unwrap();
    sigterm(&server);
    assert!(server.wait_exit().success());
    assert_eq!(
        (summary.joined, summary.refused, summary.failed),
        (48, 0, 0),
        "{summary:?}"
    );
    assert_eq!(summary.decode_errors, 0, "{summary:?}");
    assert_eq!(summary.regressions, 0, "{summary:?}");
    for session in &summary.sessions {
        assert_eq!(session.max_listed_players, Some(48), "{session:?}");
    }
    assert!(summary.partial_parts > 0, "no update was split");
    assert_eq!(
        summary.partial_parts,
        summary
            .sessions
            .iter()
            .map(|session| session.hold.partial_parts)
            .sum::<u64>()
    );
}

/// The saved QuestManager (F-861), InventoryContainerManager (F-866) and
/// PlayerHistoryTracker (F-862) join the bound managers on the next
/// channels; a repeated slot fails, and so does a lab without managers.
#[test]
fn the_saved_managers_follow_the_bound_managers() {
    use icarus_bevy::experimental::manager_open::ManagerSlot;
    let network = NetworkConfig {
        release_profile: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml"),
        ),
        ..enabled(0)
    };
    let mut bound = network::bind(&network).unwrap().unwrap();
    let saved = std::mem::take(&mut bound.saved_managers);
    let slots: Vec<ManagerSlot> = saved.iter().map(|(slot, _)| *slot).collect();
    assert_eq!(
        slots,
        [
            ManagerSlot::Quest,
            ManagerSlot::InventoryContainer,
            ManagerSlot::PlayerHistory,
            ManagerSlot::Flod
        ]
    );
    let quest = saved[0].1.clone();
    for ((slot, plan), channel) in saved.into_iter().zip(9..) {
        assert_eq!(bound.lab.add_manager_open(slot, plan).unwrap(), channel);
    }
    assert_eq!(network::MANAGER_FIRST_CHANNEL + 3, 9);
    assert!(
        bound
            .lab
            .add_manager_open(ManagerSlot::Quest, quest.clone())
            .is_err()
    );
    let mut bare = network::bind(&enabled(0)).unwrap().unwrap();
    assert!(bare.saved_managers.is_empty());
    assert!(
        bare.lab
            .add_manager_open(ManagerSlot::Quest, quest)
            .is_err()
    );
}

/// Each run's GameState carries a fresh `RichPresenceGUID` as the original
/// formats it: 32 uppercase hex digits (F-912).
#[test]
fn the_game_state_carries_a_fresh_rich_presence_guid() {
    use icarus_bevy::experimental::game_state_open::handle;
    let guid =
        |values: &icarus_bevy::experimental::game_state_open::GameStateOpenState| match values
            .values
            .get(&handle::RICH_PRESENCE_GUID)
        {
            Some(icarus_bevy::experimental::rep_layout::RepValue::Str(text)) => {
                String::from_utf16(text.units()).unwrap()
            }
            other => panic!("no RichPresenceGUID: {other:?}"),
        };
    let first = guid(&network::game_state_values().unwrap());
    let second = guid(&network::game_state_values().unwrap());
    for value in [&first, &second] {
        assert_eq!(value.len(), 32);
        assert!(
            value
                .chars()
                .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
        );
    }
    assert_ne!(first, second);
}

/// A player joining while another is joined is not host; one joining alone
/// is (F-913): the first PlayerState carries `bIsHost`, the second, joined
/// alongside, does not.
#[test]
fn only_a_player_joining_alone_is_host() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        rep_layout::{
            MovementLevel, RepLayoutCodec, RepLayoutLimits, RepValue, RotationLevel,
            bp_icarus_player_state_rep_layout, read_rep_properties,
        },
        session_open::PLAYER_STATE_CHANNEL_INDEX,
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    let (replies, _) = with_server(&mut app, move || {
        let (first, first_replies) = join_pinned_open(address, pinned, 7);
        let (second, second_replies) = join_pinned_open(address, pinned, 7);
        first.close().unwrap();
        second.close().unwrap();
        [first_replies, second_replies]
    });
    let to_client = PacketConfig {
        magic_bits: 0,
        receiver: PacketReceiver::Client,
        limits: PeerLabConfig::default().packet.packet.limits,
    };
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let layout = bp_icarus_player_state_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let hosts: Vec<bool> = replies
        .iter()
        .map(|datagrams| {
            let body = datagrams
                .iter()
                .flat_map(|datagram| read_packet(datagram, &to_client).unwrap().bunches)
                .find(|bunch| {
                    bunch.header.channel_index == PLAYER_STATE_CHANNEL_INDEX
                        && !bunch.header.has_package_map_exports
                })
                .expect("a PlayerState open");
            let open = read_actor_bunch_body(&mut body.payload.reader(), true, &codec).unwrap();
            let stream = read_rep_properties(
                &mut open.blocks[0].payload.reader(),
                &layout,
                &RepLayoutCodec {
                    actor: codec,
                    checksums: false,
                    limits: RepLayoutLimits::default(),
                },
            )
            .unwrap();
            stream
                .entries
                .iter()
                .any(|entry| entry.handle == 79 && entry.value == RepValue::Bool(true))
        })
        .collect();
    assert_eq!(hosts, [true, false]);
}

/// An authored, stageable prospect: one associated member and its saved
/// player character (`C026`) with an `IcarusActorGUID`. No supplied save.
fn returning_character_payload(user: &str, slot: i32, uid: i32) -> Vec<u8> {
    returning_characters_payload(user, slot, &[uid])
}

/// [`returning_character_payload`] with one saved character per UID, all for
/// the same member and slot.
fn returning_characters_payload(user: &str, slot: i32, uids: &[i32]) -> Vec<u8> {
    returning_characters_payload_with_state(user, slot, uids, &[])
}

fn returning_characters_payload_with_state(
    user: &str,
    slot: i32,
    uids: &[i32],
    state: &[scalar::Tag],
) -> Vec<u8> {
    saved_player_records_payload(user, slot, uids, state, false)
}

fn saved_player_records_payload(
    user: &str,
    slot: i32,
    uids: &[i32],
    state: &[scalar::Tag],
    controller: bool,
) -> Vec<u8> {
    player_payload(user, slot, uids.iter().map(|&uid| (controller, uid, state)))
}

fn player_payload<'a>(
    user: &str,
    slot: i32,
    records: impl ExactSizeIterator<Item = (bool, i32, &'a [scalar::Tag])>,
) -> Vec<u8> {
    use scalar::{Tag, stream, units};
    let member = stream(&[
        Tag::text("UserID", "StrProperty", &units(user)),
        Tag::integer("ChrSlot", slot),
    ]);
    let members = Tag::array(
        "AssociatedMembers",
        "StructProperty",
        [
            1_i32.to_le_bytes().to_vec(),
            Tag::structure("AssociatedMembers", "AssociatedMemberInfo", member).bytes(),
        ]
        .concat(),
    );
    let info = Tag::structure(
        "ProspectInfo",
        "ProspectInfo",
        stream(&[
            Tag::text("ProspectID", "StrProperty", &units("p-val")),
            members,
        ]),
    );
    let count = records.len();
    let records: Vec<u8> = records
        .flat_map(|(controller, uid, state)| {
            let mut tags = vec![
                Tag::integer(
                    if controller {
                        "PlayerRecorderVersion"
                    } else {
                        "PlayerStateRecorderVersion"
                    },
                    1,
                ),
                Tag::structure(
                    "PlayerCharacterID",
                    "PlayerCharacterID",
                    stream(&[
                        Tag::text("PlayerID", "StrProperty", &units(user)),
                        Tag::integer("ChrSlot", slot),
                    ]),
                ),
                Tag::integer("IcarusActorGUID", uid),
            ];
            tags.extend_from_slice(state);
            let character = stream(&tags);
            let body = [character, vec![0; 4]].concat();
            stream(&[
                Tag::text(
                    "ComponentClassName",
                    "StrProperty",
                    &units(if controller {
                        "/Script/Icarus.PlayerRecorderComponent"
                    } else {
                        "/Script/Icarus.PlayerStateRecorderComponent"
                    }),
                ),
                Tag::array(
                    "BinaryData",
                    "ByteProperty",
                    [
                        i32::try_from(body.len()).unwrap().to_le_bytes().to_vec(),
                        body,
                    ]
                    .concat(),
                ),
            ])
        })
        .collect();
    let blobs = Tag::array(
        "StateRecorderBlobs",
        "StructProperty",
        [
            i32::try_from(count).unwrap().to_le_bytes().to_vec(),
            Tag::structure("StateRecorderBlobs", "StateRecorderBlob", records).bytes(),
        ]
        .concat(),
    );
    stream(&[Tag::integer("Version", 2), info, blobs])
}

/// Send `Server_BeginPlayerInitialisation(slot)` and the empty friends list
/// the authority's finalisation waits for (F-973) on the controller channel
/// and return every datagram collected afterwards.
fn send_character_slot(
    client: &mut icarus_bevy::experimental::probe_client::ProbeClient,
    profile_net_version: u32,
    slot: i32,
) -> Vec<Vec<u8>> {
    send_character_slot_with(client, profile_net_version, slot, true)
}

/// `ServerFriendsListUpdated` with no friends on the controller channel.
fn send_friends_list_updated(
    client: &mut icarus_bevy::experimental::probe_client::ProbeClient,
    profile_net_version: u32,
) {
    use icarus_bevy::experimental::{
        probe_initialise::{friends_list_updated_field, initialise_codec},
        rep_rpc::BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND,
        session_open::PLAYER_CONTROLLER_CHANNEL_INDEX,
    };
    let codec = initialise_codec(profile_net_version);
    client
        .send_actor_rpc(
            PLAYER_CONTROLLER_CHANNEL_INDEX,
            &friends_list_updated_field(&codec).unwrap(),
            BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND,
            &codec.actor,
        )
        .unwrap();
}

fn send_character_slot_with(
    client: &mut icarus_bevy::experimental::probe_client::ProbeClient,
    profile_net_version: u32,
    slot: i32,
    send_friends_list: bool,
) -> Vec<Vec<u8>> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits},
        archive::ByteOrder,
        packet::{BitWriter, Payload},
        rep_rpc::{
            BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND, FieldHeader,
            SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX,
        },
        session_open::PLAYER_CONTROLLER_CHANNEL_INDEX,
    };
    let mut parameter = BitWriter::new();
    parameter.write_bit(true);
    parameter.write_bytes(&slot.to_le_bytes());
    let (_, packet_id) = client
        .send_actor_rpc(
            PLAYER_CONTROLLER_CHANNEL_INDEX,
            &FieldHeader {
                index: SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX,
                payload: Payload::from_writer(parameter),
            },
            BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND,
            &ActorChannelCodec {
                engine_net_version: profile_net_version,
                exports_enabled: false,
                has_level: true,
                order: ByteOrder::Little,
                limits: ActorChannelLimits::default(),
            },
        )
        .unwrap();
    let replies = client.collect(Duration::from_secs(2), 32).unwrap();
    if send_friends_list {
        // The query is queued by Begin; respond after its delivery.
        send_friends_list_updated(client, profile_net_version);
    }
    assert!(replies.acked.contains(&packet_id));
    replies
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect()
}

/// Service existing authored clients while a newcomer triggers official-style
/// friends-list refresh. Idle test handles otherwise cannot answer RPC118.
fn exchange_profiles_servicing(
    client: &mut ProbeClient,
    engine: u32,
    requested: i32,
    slot: i32,
    others: Vec<ProbeClient>,
) -> (Vec<Vec<u8>>, Vec<ProbeClient>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = AtomicBool::new(false);
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    thread::scope(|scope| {
        let guard = Stop(&stop);
        let mut workers = Vec::new();
        for mut other in others {
            let stop = &stop;
            workers.push(scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let replies = other.collect(Duration::from_millis(40), 32).unwrap();
                    let codec =
                        icarus_bevy::experimental::probe_initialise::initialise_codec(engine);
                    for reply in replies.replies {
                        let Ok(packet) = icarus_bevy::experimental::packet::read_packet(
                            &reply.bytes,
                            &PacketConfig {
                                receiver: PacketReceiver::Client,
                                ..probe_config().packet
                            },
                        ) else {
                            continue;
                        };
                        for bunch in packet.bunches {
                            if bunch.header.channel_index
                                != icarus_bevy::experimental::session_open::PLAYER_CONTROLLER_CHANNEL_INDEX
                                || bunch.header.open
                                || bunch.header.has_package_map_exports
                                || bunch.header.partial
                            {
                                continue;
                            }
                            let Ok(body) =
                                icarus_bevy::experimental::actor_channel::read_actor_bunch_body(
                                    &mut bunch.payload.reader(),
                                    false,
                                    &codec.actor,
                                )
                            else {
                                continue;
                            };
                            for block in body.blocks {
                                if block.target
                                    != icarus_bevy::experimental::actor_channel::BlockTarget::Actor
                                    || block.has_rep_layout
                                {
                                    continue;
                                }
                                let mut reader = block.payload.reader();
                                while !reader.at_end() {
                                    let field =
                                        icarus_bevy::experimental::rep_rpc::read_field_header(
                                            &mut reader,
                                            icarus_bevy::experimental::rep_rpc::BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND,
                                            65536,
                                        )
                                        .unwrap();
                                    if field.index == 118 {
                                        assert_eq!(field.payload.bit_len(), 0);
                                        send_friends_list_updated(&mut other, engine);
                                    }
                                }
                            }
                        }
                    }
                }
                other
            }));
        }
        let result = exchange_profiles(client, engine, requested, slot);
        drop(guard);
        (
            result,
            workers.into_iter().map(|w| w.join().unwrap()).collect(),
        )
    })
}

/// Finish the native exchange using the component GUIDs in its requests.
/// Saved UID restore waits for both loadout and bestiary answers.
fn exchange_profiles(
    client: &mut ProbeClient,
    engine: u32,
    requested_slot: i32,
    profile_slot: i32,
) -> Vec<Vec<u8>> {
    let replies = send_character_slot(client, engine, requested_slot);
    exchange_profiles_from(client, engine, requested_slot, profile_slot, replies)
}

fn exchange_profiles_from(
    client: &mut ProbeClient,
    engine: u32,
    requested_slot: i32,
    profile_slot: i32,
    replies: Vec<Vec<u8>>,
) -> Vec<Vec<u8>> {
    use icarus_bevy::experimental::{
        actor_channel::{BlockTarget, read_actor_bunch_body},
        packet::{BitWriter, Payload, read_packet},
        probe_client::ProbeProfileResponse,
        rep_rpc::{
            BACKEND_PROXY_FIELD_INDEX_BOUND, BESTIARY_MANAGER_FIELD_INDEX_BOUND,
            CLIENT_REQUEST_GET_CHARACTER_PROFILE, CLIENT_REQUEST_GET_USER_PROFILE,
            PLAYER_DATA_FIELD_INDEX_BOUND, read_field_header,
        },
        session_open::PLAYER_CONTROLLER_CHANNEL_INDEX,
    };
    let codec = icarus_bevy::experimental::probe_initialise::initialise_codec(engine);
    let request = |replies: &[Vec<u8>], expected| {
        for bytes in replies {
            for bunch in read_packet(
                bytes,
                &PacketConfig {
                    receiver: PacketReceiver::Client,
                    ..probe_config().packet
                },
            )
            .unwrap()
            .bunches
            {
                if bunch.header.channel_index != PLAYER_CONTROLLER_CHANNEL_INDEX
                    || bunch.header.open
                {
                    continue;
                }
                assert!(bunch.header.reliable);
                let body = read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor)
                    .unwrap();
                for block in body.blocks {
                    if let BlockTarget::SubObject { object, .. } = block.target {
                        let mut reader = block.payload.reader();
                        let field =
                            read_field_header(&mut reader, BACKEND_PROXY_FIELD_INDEX_BOUND, 65_536)
                                .unwrap();
                        assert!(reader.at_end());
                        assert_eq!(field.index, expected);
                        return object.guid;
                    }
                }
            }
        }
        panic!("no profile request")
    };
    // No pawn update may precede both initialisation answers.
    let has_pawn = |replies: &[Vec<u8>]| {
        replies.iter().any(|bytes| {
            read_packet(
                bytes,
                &PacketConfig {
                    receiver: PacketReceiver::Client,
                    ..probe_config().packet
                },
            )
            .unwrap()
            .bunches
            .iter()
            .any(|bunch| {
                bunch.header.channel_index
                    == icarus_bevy::experimental::pawn_open::PAWN_CHANNEL_INDEX
                    && !bunch.header.open
            })
        })
    };
    assert!(!has_pawn(&replies));
    let proxy = request(&replies, CLIENT_REQUEST_GET_USER_PROFILE);
    client
        .send_profile_response(
            PLAYER_CONTROLLER_CHANNEL_INDEX,
            proxy,
            ProbeProfileResponse {
                character: false,
                success: true,
                profile: profiles::user().rpc,
            },
            &codec,
        )
        .unwrap();
    let replies: Vec<_> = client
        .collect(Duration::from_millis(250), 32)
        .unwrap()
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    assert!(!has_pawn(&replies));
    assert_eq!(
        request(&replies, CLIENT_REQUEST_GET_CHARACTER_PROFILE),
        proxy
    );
    client
        .send_profile_response(
            PLAYER_CONTROLLER_CHANNEL_INDEX,
            proxy,
            ProbeProfileResponse {
                character: true,
                success: true,
                profile: profiles::character(profile_slot).rpc,
            },
            &codec,
        )
        .unwrap();
    let replies: Vec<_> = client
        .collect(Duration::from_millis(250), 32)
        .unwrap()
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    assert!(!has_pawn(&replies));
    let mut components = None;
    for bytes in &replies {
        for bunch in read_packet(
            bytes,
            &PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
        )
        .unwrap()
        .bunches
        {
            if bunch.header.channel_index != PLAYER_CONTROLLER_CHANNEL_INDEX || bunch.header.open {
                continue;
            }
            let body =
                read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor).unwrap();
            assert_eq!(body.blocks.len(), 3);
            let mut guids = Vec::new();
            for ((block, bound), index) in body
                .blocks
                .iter()
                .zip([
                    PLAYER_DATA_FIELD_INDEX_BOUND,
                    BESTIARY_MANAGER_FIELD_INDEX_BOUND,
                    PLAYER_DATA_FIELD_INDEX_BOUND,
                ])
                .zip([16, 4, 2])
            {
                let BlockTarget::SubObject { object, .. } = &block.target else {
                    panic!("component");
                };
                let mut reader = block.payload.reader();
                assert_eq!(
                    read_field_header(&mut reader, bound, 65_536).unwrap().index,
                    index
                );
                assert!(reader.at_end());
                guids.push(object.guid);
            }
            assert_eq!(guids[0], guids[2]);
            components = Some((guids[0], guids[1]));
        }
    }
    let (player_data, bestiary) = components.unwrap();
    // Exercise both completion orders across the saved-slot matching cases.
    let bestiary_first = requested_slot != 3;
    for bestiary_answer in [bestiary_first, !bestiary_first] {
        let mut writer = BitWriter::new();
        for bit in [true, false, true] {
            writer.write_bit(bit);
        }
        let payload = Payload::from_writer(writer);
        if bestiary_answer {
            client
                .send_bestiary_response(
                    PLAYER_CONTROLLER_CHANNEL_INDEX,
                    bestiary,
                    payload,
                    &codec.actor,
                )
                .unwrap();
        } else {
            client
                .send_loadout_response(
                    PLAYER_CONTROLLER_CHANNEL_INDEX,
                    player_data,
                    payload,
                    &codec.actor,
                )
                .unwrap();
        }
        let replies: Vec<_> = client
            .collect(Duration::from_millis(250), 32)
            .unwrap()
            .replies
            .into_iter()
            .map(|reply| reply.bytes)
            .collect();
        if bestiary_answer == bestiary_first {
            assert!(!has_pawn(&replies));
        } else {
            return replies;
        }
    }
    unreachable!()
}

/// The `IcarusUID` of a reliable, non-open pawn property bunch, if any.
fn pawn_uid_update(profile: &ReleaseProfile, datagrams: &[Vec<u8>]) -> Option<i32> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        pawn_open::PAWN_CHANNEL_INDEX,
        peer_lab::PeerLabAdmission,
        rep_layout::{RepLayoutCodec, RepLayoutLimits, RepValue, read_rep_properties},
    };
    let packet_config = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let actor = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let codec = RepLayoutCodec {
        actor,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    for bytes in datagrams {
        let Ok(packet) = read_packet(bytes, &packet_config) else {
            continue;
        };
        for bunch in packet.bunches {
            let header = &bunch.header;
            if header.channel_index != PAWN_CHANNEL_INDEX || header.open || !header.reliable {
                continue;
            }
            let body = read_actor_bunch_body(&mut bunch.payload.reader(), false, &actor).unwrap();
            let properties =
                read_rep_properties(&mut body.blocks[0].payload.reader(), &plan.layout, &codec)
                    .unwrap();
            if let Some(property) = properties
                .entries
                .iter()
                .find(|property| property.handle == 46)
            {
                assert_eq!(properties.entries.len(), 1, "only IcarusUID changes");
                let RepValue::Int(uid) = property.value else {
                    panic!("IcarusUID is an i32")
                };
                return Some(uid);
            }
        }
    }
    None
}

type DecodedPawnBlock = (
    icarus_bevy::experimental::actor_channel::BlockTarget,
    std::collections::BTreeMap<u32, icarus_bevy::experimental::rep_layout::RepValue>,
);

/// Decode History from tracker opens or reliable updates. These small opens
/// split only their exports from the complete body; Open is on that export
/// part, and the following body is the final partial (as in sent_pawn_uid).
fn tracker_histories(
    profile: &ReleaseProfile,
    channel: u32,
    datagrams: &[Vec<u8>],
    open: bool,
) -> Vec<icarus_bevy::experimental::rep_layout::RepValue> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, BlockTarget, read_actor_bunch_body},
        archive::ByteOrder,
        manager_open::{ManagerSlot, PLAYER_HISTORY_HANDLE},
        packet::read_packet,
        peer_lab::PeerLabAdmission,
        rep_layout::{RepLayoutCodec, read_rep_properties},
    };
    let plan = profile
        .manager_open_plan(
            ManagerSlot::PlayerHistory,
            PeerLabAdmission::default().map_url,
        )
        .unwrap()
        .unwrap();
    let codec = RepLayoutCodec {
        actor: ActorChannelCodec {
            engine_net_version: profile.engine_network_version,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: Default::default(),
        },
        checksums: false,
        limits: Default::default(),
    };
    let mut histories = Vec::new();
    let mut opening = false;
    for bytes in datagrams {
        let packet = read_packet(
            bytes,
            &PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
        )
        .unwrap();
        for bunch in packet.bunches {
            if bunch.header.channel_index != channel {
                continue;
            }
            if bunch.header.has_package_map_exports {
                opening |= bunch.header.open;
                continue;
            }
            let is_open = opening || bunch.header.open;
            opening = false;
            if is_open != open {
                continue;
            }
            assert!(bunch.header.reliable);
            if bunch.header.partial {
                assert!(is_open && bunch.header.partial_final && !bunch.header.partial_initial);
            }
            let mut reader = bunch.payload.reader();
            let body = read_actor_bunch_body(&mut reader, open, &codec.actor).unwrap();
            assert!(reader.at_end());
            assert_eq!(body.spawn.is_some(), open);
            assert_eq!(body.blocks[0].target, BlockTarget::Actor);
            let mut reader = body.blocks[0].payload.reader();
            let stream = read_rep_properties(&mut reader, &plan.layout, &codec).unwrap();
            assert!(reader.at_end());
            if !open {
                assert_eq!(body.blocks.len(), 1);
                assert_eq!(stream.entries.len(), 1, "only History changes");
            }
            histories.extend(
                stream
                    .entries
                    .into_iter()
                    .filter(|entry| entry.handle == PLAYER_HISTORY_HANDLE)
                    .map(|entry| entry.value),
            );
        }
    }
    histories
}

#[test]
fn new_players_append_history_for_every_open_tracker_and_later_opens() {
    use icarus_bevy::experimental::{
        manager_open::{ManagerSlot, PLAYER_HISTORY_HANDLE},
        prospect_info::PlayerHistoryEntry,
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let config = NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    };
    let mut bound = network::bind(&config).unwrap().unwrap();
    let saved_entry = PlayerHistoryEntry {
        user_id: "previous-player".encode_utf16().collect(),
        chr_slot: 2,
        cached_character_name: "previous-name".encode_utf16().collect(),
    };
    let plan = bound
        .saved_managers
        .iter()
        .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
        .unwrap()
        .1
        .clone()
        .with_player_history(std::slice::from_ref(&saved_entry))
        .unwrap();
    let channel = bound
        .lab
        .add_manager_open(ManagerSlot::PlayerHistory, plan.clone())
        .unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, bound.lab).unwrap();
    let profile_for_gate = profile.clone();
    let ((mut first, mut second), _) = with_server(&mut app, move || {
        let (first, _) = join_pinned_open(address, pinned, 32);
        let (second, _) = join_pinned_open(address, pinned, 32);
        (first, second)
    });
    assert_eq!(
        counts(&app).player_history_appends,
        0,
        "Join alone does not add History"
    );
    let ((first_client, second_client, first_updates, second_updates), _) =
        with_server(&mut app, move || {
            // The first controller has not sent its friends list, so the
            // completed second player does not finalise (F-973).
            let blocked = exchange_profiles(&mut second, engine, 9, 3);
            assert!(tracker_histories(&profile_for_gate, channel, &blocked, false).is_empty());
            send_friends_list_updated(&mut first, engine);
            let second_updates = second
                .collect(Duration::from_millis(250), 32)
                .unwrap()
                .replies
                .into_iter()
                .map(|reply| reply.bytes)
                .collect::<Vec<_>>();
            let first_updates = first
                .collect(Duration::from_millis(250), 32)
                .unwrap()
                .replies
                .into_iter()
                .map(|reply| reply.bytes)
                .collect::<Vec<_>>();
            (first, second, first_updates, second_updates)
        });
    let expected = plan
        .clone()
        .with_player_history(&[
            saved_entry,
            PlayerHistoryEntry {
                user_id: NET_ID_HEX.encode_utf16().collect(),
                chr_slot: 3,
                cached_character_name: "authored-character".encode_utf16().collect(),
            },
        ])
        .unwrap()
        .values[&PLAYER_HISTORY_HANDLE]
        .clone();
    for updates in [&first_updates, &second_updates] {
        assert_eq!(
            tracker_histories(&profile, channel, updates, false),
            std::slice::from_ref(&expected)
        );
    }
    let ((third, opens), _) = with_server(&mut app, move || join_pinned_open(address, pinned, 32));
    assert_eq!(
        tracker_histories(&profile, channel, &opens, true),
        [expected]
    );
    let status = counts(&app);
    assert_eq!(
        (
            status.player_history_appends,
            status.player_history_duplicates,
            status.player_history_errors
        ),
        (1, 0, 0)
    );
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(status.player_history_appends, stats.player_history_appends);
    for text in [
        serde_json::to_string(&status).unwrap(),
        format!("{:?}", app.world().resource::<PeerLab>()),
    ] {
        for private in [
            NET_ID_HEX,
            NAME_SENTINEL,
            "authored-character",
            "authored-profile-user",
        ] {
            assert!(!text.contains(private));
        }
    }
    with_server(&mut app, move || {
        first_client.close().unwrap();
        second_client.close().unwrap();
        third.close().unwrap();
    });
}

/// The production bind enables connected-player records (Mode A) with the
/// pinned release; a finalised player gets exactly one record creation, and
/// `network.connected_player_records = false` finalises the same player
/// without one.
#[test]
fn production_bind_creates_one_connected_player_record_after_finalisation() {
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    for records in [true, false] {
        let config = NetworkConfig {
            release_profile: Some(release_toml()),
            connected_player_records: records,
            ..enabled(0)
        };
        let bound = network::bind(&config).unwrap().unwrap();
        assert_eq!(bound.lab.has_connected_player_records(), records);
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, bound.lab).unwrap();
        let (client, _) = with_server(&mut app, move || {
            let (mut client, _) = join_pinned_open(address, pinned, 32);
            exchange_profiles(&mut client, engine, 9, 3);
            send_friends_list_updated(&mut client, engine);
            client.collect(Duration::from_millis(250), 32).unwrap();
            client
        });
        let status = counts(&app);
        assert_eq!(status.players_finalised, 1, "records={records}");
        let expected = u64::from(records);
        assert_eq!(status.connected_player_records_created, expected);
        assert_eq!(status.connected_player_record_creations_sent, expected);
        assert_eq!(status.connected_player_array_updates_sent, expected);
        assert_eq!(status.connected_player_record_errors, 0);
        assert_eq!(status.connected_player_record_sends_deferred, 0);
        let readiness = app.world().resource::<PeerLab>().readiness_counts();
        assert_eq!(
            readiness.connected_player_records.registered,
            usize::from(records)
        );
        assert_eq!(
            readiness.connected_player_records.creations_queued,
            usize::from(records)
        );
        with_server(&mut app, move || client.close().unwrap());
        assert_eq!(
            counts(&app).connected_player_records_removed,
            expected,
            "records={records}"
        );
    }
}

/// `[network].connected_player_records` defaults to on; the production bind
/// leaves records off when it is false, and for a pinned build whose release
/// carries no derived record class (3.0.32).
#[test]
fn production_records_follow_the_switch_and_the_release_chain() {
    let defaults = NetworkConfig::default();
    assert!(defaults.connected_player_records);
    let parsed: ServerConfig =
        toml::from_str("[network]\nconnected_player_records = false\n").unwrap();
    assert!(!parsed.network.connected_player_records);
    assert!(parsed.validate().is_ok());
    let parsed: ServerConfig = toml::from_str("[network]\nenabled = true\n").unwrap();
    assert!(parsed.network.connected_player_records);
    // The frozen 3.0.32 profile carries no connected-player record chain.
    let path = ReleaseProfile::fixture_path("3.0.32");
    for (release, records, expected) in [
        (release_toml(), true, true),
        (release_toml(), false, false),
        (path, true, false),
    ] {
        let config = NetworkConfig {
            release_profile: Some(release.clone()),
            connected_player_records: records,
            ..enabled(0)
        };
        let bound = network::bind(&config).unwrap().unwrap();
        assert!(bound.lab.has_game_state_open(), "{}", release.display());
        assert_eq!(
            bound.lab.has_connected_player_records(),
            expected,
            "{} records={records}",
            release.display()
        );
    }
}

/// The controller possession updates (whole, reliable, nonopening
/// controller-channel bunches with one actor property block) among
/// `datagrams`, decoded against `layout` as `(handle, value)` entries.
fn possession_updates(
    profile: &ReleaseProfile,
    layout: &[icarus_bevy::experimental::rep_layout::RepCommand],
    datagrams: &[Vec<u8>],
) -> Vec<Vec<(u32, icarus_bevy::experimental::rep_layout::RepValue)>> {
    actor_property_updates(
        profile,
        icarus_bevy::experimental::session_open::PLAYER_CONTROLLER_CHANNEL_INDEX,
        layout,
        datagrams,
        true,
    )
}

/// Whole, nonopening bunches on `channel`, reliable or unreliable as
/// `reliable` says, with one actor property block among `datagrams`, decoded
/// against `layout` as `(handle, value)`.
fn actor_property_updates(
    profile: &ReleaseProfile,
    channel: u32,
    layout: &[icarus_bevy::experimental::rep_layout::RepCommand],
    datagrams: &[Vec<u8>],
    reliable: bool,
) -> Vec<Vec<(u32, icarus_bevy::experimental::rep_layout::RepValue)>> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, BlockTarget, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        rep_layout::{RepLayoutCodec, read_rep_properties},
    };
    let codec = RepLayoutCodec {
        actor: ActorChannelCodec {
            engine_net_version: profile.engine_network_version,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: Default::default(),
        },
        checksums: false,
        limits: Default::default(),
    };
    let mut updates = Vec::new();
    for bytes in datagrams {
        let packet = read_packet(
            bytes,
            &PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
        )
        .unwrap();
        for bunch in packet.bunches {
            let header = &bunch.header;
            if header.channel_index != channel
                || header.reliable != reliable
                || header.open
                || header.partial
                || header.has_package_map_exports
            {
                continue;
            }
            let body =
                read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor).unwrap();
            let [block] = body.blocks.as_slice() else {
                continue;
            };
            if !block.has_rep_layout {
                continue;
            }
            assert_eq!(block.target, BlockTarget::Actor);
            let mut reader = block.payload.reader();
            let stream = read_rep_properties(&mut reader, layout, &codec).unwrap();
            updates.push(
                stream
                    .entries
                    .into_iter()
                    .map(|entry| (entry.handle, entry.value))
                    .collect(),
            );
        }
    }
    updates
}

/// `[network].controller_possession_properties` defaults to on: the
/// production bind then sends exactly one possession update per joined
/// player, naming one pawn as handles 17 and 20 (F-1074), and none when it is
/// false; the player finalises and gets its record either way.
#[test]
fn production_bind_sends_one_possession_update_per_joined_player() {
    use icarus_bevy::experimental::{peer_lab::PeerLabAdmission, rep_layout::RepValue};
    assert!(NetworkConfig::default().controller_possession_properties);
    let parsed: ServerConfig =
        toml::from_str("[network]\ncontroller_possession_properties = false\n").unwrap();
    assert!(!parsed.network.controller_possession_properties);
    assert!(parsed.validate().is_ok());
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let layout = profile
        .player_controller_open_plan(PeerLabAdmission::default().map_url, [0.0; 3])
        .unwrap()
        .unwrap()
        .actor_layout;
    for possession in [true, false] {
        let config = NetworkConfig {
            release_profile: Some(release_toml()),
            controller_possession_properties: possession,
            ..enabled(0)
        };
        let bound = network::bind(&config).unwrap().unwrap();
        assert_eq!(bound.lab.has_controller_possession_properties(), possession);
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, bound.lab).unwrap();
        let ((client, datagrams), _) = with_server(&mut app, move || {
            let (mut client, mut datagrams) = join_pinned_open(address, pinned, 32);
            datagrams.extend(exchange_profiles(&mut client, engine, 9, 3));
            send_friends_list_updated(&mut client, engine);
            datagrams.extend(
                client
                    .collect(Duration::from_millis(250), 32)
                    .unwrap()
                    .replies
                    .into_iter()
                    .map(|reply| reply.bytes),
            );
            (client, datagrams)
        });
        let updates = possession_updates(&profile, &layout, &datagrams);
        assert_eq!(
            updates.len(),
            usize::from(possession),
            "possession={possession}"
        );
        for entries in &updates {
            let [(17, pawn), (20, character)] = entries.as_slice() else {
                panic!("handles 17 and 20 only: {entries:?}");
            };
            assert!(matches!(pawn, RepValue::Object(_)));
            assert_eq!(pawn, character);
        }
        let status = counts(&app);
        let expected = u64::from(possession);
        assert_eq!(status.controller_possession_updates_sent, expected);
        assert_eq!(status.controller_possession_errors, 0);
        assert_eq!(status.controller_possession_sends_deferred, 0);
        assert_eq!(status.players_finalised, 1, "possession={possession}");
        assert_eq!(status.connected_player_record_creations_sent, 1);
        let readiness = app.world().resource::<PeerLab>().readiness_counts();
        assert_eq!(
            readiness.controller_possession.queued,
            usize::from(possession)
        );
        assert_eq!(readiness.controller_possession.pending_send, 0);
        with_server(&mut app, move || client.close().unwrap());
    }
}

/// The frozen-movement releases among `datagrams`: whole unreliable pawn
/// property updates carrying only `bServerFrozenMovement` (sent unreliable,
/// as the original sends it), with its value.
fn frozen_movement_updates(profile: &ReleaseProfile, datagrams: &[Vec<u8>]) -> Vec<bool> {
    use icarus_bevy::experimental::{
        pawn_open::{PAWN_CHANNEL_INDEX, handle},
        peer_lab::PeerLabAdmission,
        rep_layout::RepValue,
    };
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let wire = plan
        .layout_version
        .wire_handle(handle::SERVER_FROZEN_MOVEMENT)
        .unwrap();
    actor_property_updates(profile, PAWN_CHANNEL_INDEX, &plan.layout, datagrams, false)
        .into_iter()
        .map(|entries| match entries.as_slice() {
            [(found, RepValue::Bool(frozen))] if *found == wire => *frozen,
            other => panic!("a pawn update other than the release: {other:?}"),
        })
        .collect()
}

fn replies(collected: icarus_bevy::experimental::probe_client::Collected) -> Vec<Vec<u8>> {
    collected
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect()
}

/// `[network].server_frozen_movement_release` defaults to on with no delay.
/// Over the production bind and the project's own client, a joining player
/// gets exactly one pawn update setting `bServerFrozenMovement` false (the
/// pawn opened with it true), sent no earlier than the configured delay after
/// its own connected-player record's ACK (none while the finalised player's
/// record is unACKed), and that update's own ACK is counted; switched off it
/// sends none.
#[test]
fn production_bind_releases_frozen_movement_once_after_the_record_ack() {
    use icarus_bevy::experimental::peer_lab::FrozenMovementObservation;
    let defaults = NetworkConfig::default();
    assert!(defaults.server_frozen_movement_release);
    assert_eq!(defaults.server_frozen_movement_release_delay_ms, 0);
    let parsed: ServerConfig = toml::from_str(
        "[network]\nserver_frozen_movement_release = false\nserver_frozen_movement_release_delay_ms = 10000\n",
    )
    .unwrap();
    assert!(!parsed.network.server_frozen_movement_release);
    assert_eq!(
        parsed.network.server_frozen_movement_release_delay_ms,
        10_000
    );
    assert!(parsed.validate().is_ok());
    let over: ServerConfig =
        toml::from_str("[network]\nserver_frozen_movement_release_delay_ms = 600001\n").unwrap();
    assert!(over.validate().is_err());
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    for (release, delay_ms) in [(true, 0_u64), (false, 0), (true, 400)] {
        let config = NetworkConfig {
            release_profile: Some(release_toml()),
            server_frozen_movement_release: release,
            server_frozen_movement_release_delay_ms: delay_ms,
            ..enabled(0)
        };
        let bound = network::bind(&config).unwrap().unwrap();
        let delay = Duration::from_millis(delay_ms);
        assert_eq!(
            bound.lab.frozen_movement_release_delay(),
            release.then_some(delay)
        );
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, bound.lab).unwrap();
        // Finalise (the friends list rides with Begin); the record follows,
        // and the client has sent nothing since, so nothing ACKs it yet.
        let ((client, before), _) = with_server(&mut app, move || {
            let (mut client, mut datagrams) = join_pinned_open(address, pinned, 32);
            datagrams.extend(exchange_profiles(&mut client, engine, 9, 3));
            datagrams.extend(replies(
                client.collect(Duration::from_millis(250), 32).unwrap(),
            ));
            (client, datagrams)
        });
        let label = format!("release={release} delay={delay_ms}");
        let status = counts(&app);
        assert_eq!(status.players_finalised, 1, "{label}");
        assert_eq!(status.connected_player_record_creations_sent, 1);
        assert_eq!(status.connected_player_record_creations_acked, 0);
        assert_eq!(status.frozen_movement_releases_scheduled, 0);
        assert!(
            frozen_movement_updates(&profile, &before).is_empty(),
            "finalised, record unACKed: no release yet ({label})"
        );
        // Keep ACKing until the release (if any) and its own ACK.
        let ((client, datagrams), _) = with_server(&mut app, move || {
            let mut client = client;
            let mut datagrams = Vec::new();
            for window in [
                delay + Duration::from_millis(400),
                Duration::from_millis(150),
            ] {
                client.keepalive().unwrap();
                datagrams.extend(replies(client.collect(window, 32).unwrap()));
            }
            client.keepalive().unwrap();
            (client, datagrams)
        });
        let status = counts(&app);
        assert_eq!(status.connected_player_record_creations_acked, 1, "{label}");
        let expected: &[bool] = if release { &[false] } else { &[] };
        assert_eq!(
            frozen_movement_updates(&profile, &datagrams),
            expected,
            "{label}"
        );
        let release_count = u64::from(release);
        assert_eq!(status.frozen_movement_releases_scheduled, release_count);
        assert_eq!(status.frozen_movement_releases_sent, release_count);
        assert_eq!(status.frozen_movement_releases_acked, release_count);
        assert_eq!(status.frozen_movement_release_errors, 0);
        assert_eq!(status.frozen_movement_release_resends, 0);
        assert_eq!(status.frozen_movement_release_sends_deferred, 0);
        let lab = app.world().resource::<PeerLab>();
        let readiness = lab.readiness_counts().frozen_movement_release;
        assert_eq!(readiness.settled, usize::from(release));
        assert_eq!(readiness.awaiting_delay + readiness.pending_send, 0);
        let [observation] = lab.frozen_movement_observations()[..] else {
            panic!("one session");
        };
        let FrozenMovementObservation {
            record_acked_ms,
            release_due_ms,
            release_sent_ms,
            release_acked_ms,
            release_failed,
            ..
        } = observation;
        assert!(!release_failed);
        if release {
            let acked = record_acked_ms.unwrap();
            assert_eq!(release_due_ms, Some(acked + delay_ms));
            assert!(release_sent_ms.unwrap() >= acked + delay_ms, "{label}");
            assert!(release_acked_ms.unwrap() >= release_sent_ms.unwrap());
        } else {
            assert_eq!(
                (record_acked_ms, release_sent_ms, release_acked_ms),
                (None, None, None)
            );
        }
        assert_eq!(observation.pawn_inbound.reliable_bunches, 0);
        // Exactly once: further traffic and ACKs send no second release. One
        // client bunch on the pawn channel is counted for its connection.
        let (client, _) = with_server(&mut app, move || {
            use icarus_bevy::experimental::{
                packet::{BitWriter, Payload},
                pawn_open::PAWN_CHANNEL_INDEX,
            };
            let mut client = client;
            let mut body = BitWriter::new();
            body.write_bit(false);
            client
                .send_actor_payload(PAWN_CHANNEL_INDEX, Payload::from_writer(body))
                .unwrap();
            assert!(
                frozen_movement_updates(
                    &ReleaseProfile::load(&release_toml()).unwrap(),
                    &replies(client.collect(Duration::from_millis(200), 32).unwrap()),
                )
                .is_empty()
            );
            client.keepalive().unwrap();
            client
        });
        assert_eq!(counts(&app).frozen_movement_releases_sent, release_count);
        let lab = app.world().resource::<PeerLab>();
        let [observation] = lab.frozen_movement_observations()[..] else {
            panic!("one session");
        };
        assert_eq!(observation.pawn_inbound.reliable_bunches, 1, "{label}");
        assert_eq!(observation.pawn_inbound.unreliable_bunches, 0);
        assert!(observation.pawn_inbound.last_bunch_ms.is_some());
        assert_eq!(lab.stats().pawn_bunches_received_reliable, 1);
        with_server(&mut app, move || client.close().unwrap());
        if !release {
            let close = counts(&app).last_client_control_close.unwrap();
            let close = serde_json::to_value(close).unwrap();
            assert_eq!(close["own_record_ack"], "earlier");
            assert!(close.get("frozen_movement_release").is_none());
        }
    }
}

#[test]
fn production_close_reports_the_release_service_pass_after_the_record_ack() {
    #[derive(Debug, PartialEq, Eq)]
    enum AckTiming {
        InClosePacket,
        QueuedTogether,
        SplitPolls,
    }

    use AckTiming::{InClosePacket, QueuedTogether, SplitPolls};
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    for (timing, delay_ms, state) in [
        (InClosePacket, 0, "due"),
        (QueuedTogether, 0, "due"),
        (SplitPolls, 0, "acked"),
        (SplitPolls, 600_000, "awaiting_delay"),
    ] {
        let label = format!("{timing:?}, delay={delay_ms}ms");
        let config = NetworkConfig {
            release_profile: Some(release_toml()),
            server_frozen_movement_release_delay_ms: delay_ms,
            ..enabled(0)
        };
        let (mut app, address) = server_app(&config);
        let ((mut client, datagrams), _) = with_server(&mut app, move || {
            let (mut client, mut datagrams) = join_pinned_open(address, pinned, 32);
            datagrams.extend(exchange_profiles(&mut client, engine, 9, 3));
            datagrams.extend(replies(
                client.collect(Duration::from_millis(250), 32).unwrap(),
            ));
            (client, datagrams)
        });
        let before = counts(&app);
        assert_eq!(before.players_finalised, 1, "{label}");
        assert_eq!(before.connected_player_record_creations_sent, 1, "{label}");
        assert_eq!(before.connected_player_record_creations_acked, 0, "{label}");
        assert!(frozen_movement_updates(&profile, &datagrams).is_empty());

        let accepted = |app: &App| app.world().resource::<PeerLab>().stats().data_accepted;
        let before_accepted = accepted(&app);
        let ack_packet = (timing != InClosePacket).then(|| client.keepalive().unwrap());
        let split = timing == SplitPolls;
        let sent = split && delay_ms == 0;
        let release_count = u64::from(sent);
        if split {
            app.update();
            assert_eq!(accepted(&app) - before_accepted, 1, "{label}");
            let live = counts(&app);
            assert_eq!(live.active_peers, 1, "{label}");
            assert_eq!(live.connected_player_record_creations_acked, 1, "{label}");
            assert_eq!(live.frozen_movement_releases_sent, release_count, "{label}");
            assert_eq!(live.frozen_movement_releases_acked, 0, "{label}");
            let collected = client.collect(Duration::from_millis(250), 32).unwrap();
            assert!(collected.acked.contains(&ack_packet.unwrap()), "{label}");
            let expected: &[bool] = if sent { &[false] } else { &[] };
            assert_eq!(
                frozen_movement_updates(&profile, &replies(collected)),
                expected,
                "{label}"
            );
        }
        let close_packet = client.close().unwrap();
        assert_ne!(ack_packet, Some(close_packet), "{label}");
        app.update();

        assert_eq!(
            accepted(&app) - before_accepted,
            1 + u64::from(ack_packet.is_some()),
            "{label}"
        );
        let status = counts(&app);
        assert_eq!(status.active_peers, 0, "{label}");
        assert_eq!(status.closed_by_client, 1, "{label}");
        assert_eq!(status.connected_player_record_creations_acked, 1, "{label}");
        assert_eq!(status.frozen_movement_releases_scheduled, 1, "{label}");
        assert_eq!(
            status.frozen_movement_releases_sent, release_count,
            "{label}"
        );
        assert_eq!(
            status.frozen_movement_releases_acked, release_count,
            "{label}"
        );
        let close = serde_json::to_value(status.last_client_control_close.unwrap()).unwrap();
        assert_eq!(close["reason"], 0, "{label}");
        assert_eq!(close["phase"], "finalised", "{label}");
        let record_ack = if timing == InClosePacket {
            "in_close_packet"
        } else {
            "earlier"
        };
        assert_eq!(close["own_record_ack"], record_ack, "{label}");
        let release = &close["frozen_movement_release"];
        assert_eq!(release["state"], state, "{label}");
        assert_eq!(release["service_pass_reached"], split, "{label}");
        assert_eq!(release["sent"], sent, "{label}");
        assert_eq!(release["deferred"], false, "{label}");
        assert_eq!(release["relocation_held"], false, "{label}");
        if sent {
            assert!(release.get("pawn").is_none(), "{label}");
        } else {
            assert_eq!(release["pawn"], "settled", "{label}");
        }
    }
}

/// `[network].pawn_move_acks` defaults to off and the server binary can turn
/// it on (it is no gated effect): the production bind then enables move
/// acknowledgements whenever the release opens the pawn, and leaves them off
/// without one. The wire behaviour is the lab's `move_acks` tests.
#[test]
fn production_bind_enables_pawn_move_acks_only_when_configured_with_a_pawn() {
    assert!(!NetworkConfig::default().pawn_move_acks);
    let parsed: ServerConfig = toml::from_str("[network]\npawn_move_acks = true\n").unwrap();
    assert!(parsed.network.pawn_move_acks);
    assert!(parsed.validate().is_ok());
    for acks in [false, true] {
        let config = NetworkConfig {
            release_profile: Some(release_toml()),
            pawn_move_acks: acks,
            ..enabled(0)
        };
        let bound = network::bind(&config).unwrap().unwrap();
        assert_eq!(bound.lab.has_pawn_move_acks(), acks);
    }
    // No release profile, so no pawn open: left off.
    let bound = network::bind(&NetworkConfig {
        pawn_move_acks: true,
        ..enabled(0)
    })
    .unwrap()
    .unwrap();
    assert!(!bound.lab.has_pawn_move_acks());
}

/// `[network.spawn]` (F-1139): absent by default and omitted when written;
/// authored points parse, validate and reach the production bind; unknown
/// keys, malformed points, too many points or out-of-bound values refuse the
/// configuration; points without a release (no controller open) refuse the
/// bind rather than being ignored. The wire is the lab's `spawn_placement`
/// tests.
#[test]
fn production_spawn_points_parse_validate_and_reach_the_bind() {
    use icarus_bevy::spawn_placement::{SpawnConfig, SpawnPoint};
    assert!(NetworkConfig::default().spawn.is_empty());
    let written = toml::to_string(&ServerConfig::default()).unwrap();
    assert!(!written.contains("spawn"), "{written}");
    let text = "[network]\nrelease_profile = \"config/release.toml\"\n[network.spawn]\npoints = [\n  { x = 1000, y = -2000.5, z = 30000, yaw = 90 },\n  { x = -5, y = 6, z = 7 },\n]\n";
    let parsed: ServerConfig = toml::from_str(text).unwrap();
    parsed.validate().unwrap();
    assert_eq!(
        parsed.network.spawn.points,
        [
            SpawnPoint {
                x: 1000.0,
                y: -2000.5,
                z: 30_000.0,
                yaw: Some(90.0)
            },
            SpawnPoint {
                x: -5.0,
                y: 6.0,
                z: 7.0,
                yaw: None
            }
        ]
    );
    // Round trip: written with the points, read back equal.
    let rewritten: ServerConfig = toml::from_str(&toml::to_string(&parsed).unwrap()).unwrap();
    assert_eq!(rewritten.network.spawn, parsed.network.spawn);
    for bad in [
        "[network.spawn]\npoint = []\n",
        "[network.spawn]\npoints = [{ x = 1, y = 2, z = 3, roll = 0 }]\n",
        "[network.spawn]\npoints = [{ x = 1, y = 2 }]\n",
        "[network.spawn]\npoints = [{ x = \"1\", y = 2, z = 3 }]\n",
        "[network]\nspawn = 3\n",
        "[network]\nspawn_points = []\n",
    ] {
        assert!(toml::from_str::<ServerConfig>(bad).is_err(), "{bad}");
    }
    // Released, so only the points themselves can fail validation.
    let released = "[network]\nrelease_profile = \"config/release.toml\"\n";
    for bad in [
        "[network.spawn]\npoints = [{ x = 1048577, y = 0, z = 0 }]\n",
        "[network.spawn]\npoints = [{ x = 0, y = 0, z = nan }]\n",
        "[network.spawn]\npoints = [{ x = 0, y = 0, z = 0, yaw = 400 }]\n",
    ] {
        let parsed: ServerConfig = toml::from_str(&format!("{released}{bad}")).unwrap();
        assert!(parsed.validate().is_err(), "{bad}");
    }
    // Valid points without a release profile: refused by validation.
    let parsed: ServerConfig =
        toml::from_str("[network.spawn]\npoints = [{ x = 0, y = 0, z = 0 }]\n").unwrap();
    assert!(parsed.validate().is_err());
    let many = format!(
        "{released}[network.spawn]\npoints = [{}]\n",
        vec!["{ x = 0, y = 0, z = 0 }"; 65].join(", ")
    );
    let parsed: ServerConfig = toml::from_str(&many).unwrap();
    assert!(parsed.validate().is_err());
    let spawn = SpawnConfig {
        points: vec![SpawnPoint {
            x: 100.0,
            y: 200.0,
            z: 300.0,
            yaw: None,
        }],
    };
    let bound = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        spawn: spawn.clone(),
        ..enabled(0)
    })
    .unwrap()
    .unwrap();
    assert_eq!(bound.lab.spawn_point_count(), 1);
    assert!(
        network::bind(&NetworkConfig {
            spawn,
            ..enabled(0)
        })
        .is_err()
    );
}

#[test]
fn player_history_pressure_coalesces_appends_and_converges_after_ack_and_reconnect() {
    use icarus_bevy::{
        actor_uids::ActorUidLibrary,
        experimental::{
            game_state_open::GAME_STATE_CHANNEL_INDEX,
            manager_open::{ManagerSlot, PLAYER_HISTORY_HANDLE},
            packet_lab::DEFAULT_SENT_CAPACITY,
            peer_lab::PeerLabAdmission,
            prospect_info::PlayerHistoryEntry,
            session_open::{ActorOpenSpec, PathSegment, map_level_chain},
        },
    };

    let (mut lab, profile) = uid_lab(ActorUidLibrary::with_random(|| 7));
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let map = PeerLabAdmission::default().map_url;
    lab.enable_player_state_open(profile.player_state_open_plan(map).unwrap().unwrap())
        .unwrap();
    let history = profile
        .manager_open_plan(ManagerSlot::PlayerHistory, map)
        .unwrap()
        .unwrap();
    lab.enable_game_state_open(
        profile.game_state_open_plan(map).unwrap().unwrap(),
        network::game_state_values().unwrap(),
        GAME_STATE_CHANNEL_INDEX,
    )
    .unwrap();
    let channel = network::MANAGER_FIRST_CHANNEL;
    lab.enable_manager_opens(vec![(ManagerSlot::PlayerHistory, history.clone())], channel)
        .unwrap();
    let expected = history
        .with_player_history(&[3, 4].map(|slot| PlayerHistoryEntry {
            user_id: NET_ID_HEX.encode_utf16().collect(),
            chr_slot: slot,
            cached_character_name: "authored-character".encode_utf16().collect(),
        }))
        .unwrap()
        .values[&PLAYER_HISTORY_HANDLE]
        .clone();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let ((mut blocked, healthy), _) = with_server(&mut app, move || {
        // No GameState clocks. B's absent friends list
        // keeps A's completed profiles from finalising until after saturation.
        let (mut first, _) = join_pinned_open(address, pinned, 32);
        let (second, _) = join_pinned_open(address, pinned, 32);
        exchange_profiles(&mut first, engine, 3, 3);
        (first, second)
    });
    assert_eq!(counts(&app).player_history_appends, 0);
    assert_eq!(
        app.world().resource::<PeerLab>().stats().players_finalised,
        0
    );
    let ((mut blocked, healthy, healthy_requests), _) = with_server(&mut app, move || {
        let mut healthy = healthy;
        let requests = send_character_slot_with(&mut healthy, engine, 4, false);
        blocked.collect(Duration::from_millis(100), 32).unwrap();
        send_friends_list_updated(&mut blocked, engine);
        blocked.collect(Duration::from_millis(100), 32).unwrap();
        (blocked, healthy, requests)
    });
    let connection = app.world().resource::<PeerLab>().joined_connections()[0];
    let pressure_actor = 42;
    assert!(
        app.world_mut()
            .resource_mut::<PeerLab>()
            .open_actor(
                connection,
                pressure_actor,
                ActorOpenSpec {
                    actor: 0,
                    archetype: vec![
                        PathSegment::new("Default__HistoryPressure_C", 0x1234_5678, false),
                        PathSegment::new("/Game/Lab/HistoryPressure", 0, false),
                    ],
                    level: map_level_chain(map).unwrap(),
                    location: Some([0.0; 3]),
                    rotation: None,
                    velocity: None,
                    blocks: Vec::new(),
                },
                16,
                engine,
            )
            .is_some()
    );
    assert!(
        !blocked
            .collect(Duration::from_millis(250), 32)
            .unwrap()
            .replies
            .is_empty()
    );
    blocked.keepalive().unwrap();
    app.world_mut().resource_mut::<PeerLab>().poll();
    assert_eq!(
        blocked
            .collect(Duration::from_secs(2), 1)
            .unwrap()
            .replies
            .len(),
        1
    );
    // Fill the remaining records through public movement sends, draining UDP
    // without ACKs. Other session packets may already occupy several records.
    let mut queued = 0;
    for step in 1..=DEFAULT_SENT_CAPACITY {
        if !app
            .world_mut()
            .resource_mut::<PeerLab>()
            .update_actor_movement(connection, pressure_actor, [step as f32, 0.0, 0.0], engine)
        {
            break;
        }
        queued += 1;
        assert_eq!(
            blocked
                .collect(Duration::from_secs(2), 1)
                .unwrap()
                .replies
                .len(),
            1
        );
    }
    assert!(queued > 0 && queued < DEFAULT_SENT_CAPACITY);
    assert!(
        app.world()
            .resource::<PeerLab>()
            .stats()
            .actor_update_errors
            > 0
    );
    let ((healthy, healthy_updates), _) = with_server(&mut app, move || {
        let mut healthy = healthy;
        // FriendsList finalises A, then these answers finalise B. Both History
        // revisions must remain deliverable while A has no outgoing capacity.
        send_friends_list_updated(&mut healthy, engine);
        let updates = exchange_profiles_from(&mut healthy, engine, 4, 4, healthy_requests);
        (healthy, updates)
    });
    assert_eq!(counts(&app).player_history_appends, 2);
    assert_eq!(
        app.world().resource::<PeerLab>().stats().players_finalised,
        2
    );
    assert_eq!(
        tracker_histories(&profile, channel, &healthy_updates, false),
        std::slice::from_ref(&expected),
        "an independently healthy peer receives the complete latest History"
    );
    let errors = counts(&app).player_history_errors;
    assert!(errors > 0, "History encounters the saturated send queue");
    for _ in 0..8 {
        app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert_eq!(
        counts(&app).player_history_errors,
        errors,
        "a blocked revision does not spin without notification progress"
    );
    let before_ack: Vec<_> = blocked
        .collect(Duration::from_millis(50), 32)
        .unwrap()
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    assert!(tracker_histories(&profile, channel, &before_ack, false).is_empty());

    // The real ACK releases A's full ring. Only the latest unsent revision
    // should be queued, not an obsolete intermediate array or a new append.
    blocked.keepalive().unwrap();
    app.world_mut().resource_mut::<PeerLab>().poll();
    let repaired: Vec<_> = blocked
        .collect(Duration::from_millis(250), 32)
        .unwrap()
        .replies
        .into_iter()
        .map(|reply| reply.bytes)
        .collect();
    assert_eq!(
        tracker_histories(&profile, channel, &repaired, false),
        std::slice::from_ref(&expected)
    );
    assert_eq!(counts(&app).player_history_appends, 2);
    assert_eq!(counts(&app).player_history_duplicates, 0);

    // ACK the queued revision and advance once more: successful delivery must
    // not trigger another application-level send on subsequent ACK progress.
    for _ in 0..2 {
        blocked.keepalive().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
        let packets: Vec<_> = blocked
            .collect(Duration::from_millis(250), 32)
            .unwrap()
            .replies
            .into_iter()
            .map(|reply| reply.bytes)
            .collect();
        assert!(tracker_histories(&profile, channel, &packets, false).is_empty());
    }
    blocked.close().unwrap();
    app.world_mut().resource_mut::<PeerLab>().poll();
    let ((reconnected, opens), _) =
        with_server(&mut app, move || join_pinned_open(address, pinned, 32));
    assert_eq!(
        tracker_histories(&profile, channel, &opens, true),
        [expected]
    );
    assert_eq!(counts(&app).player_history_appends, 2);
    assert_eq!(app.world().resource::<PeerLab>().stats().peers_failed, 0);
    assert_eq!(app.world().resource::<PeerLab>().stats().io_errors, 0);
    reconnected.close().unwrap();
    healthy.close().unwrap();
    app.world_mut().resource_mut::<PeerLab>().poll();
    assert_eq!(app.world().resource::<PeerLab>().peer_count(), 0);
}

#[test]
fn only_saved_controllers_choose_returning_history_and_duplicates_keep_their_name() {
    use icarus_bevy::{
        experimental::{
            manager_open::{ManagerSlot, PLAYER_HISTORY_HANDLE},
            prospect_info::PlayerHistoryEntry,
        },
        prospect,
    };
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Controller,
        OtherSlot,
        CharacterOnly,
        Duplicate,
    }
    for case in [
        Case::Controller,
        Case::OtherSlot,
        Case::CharacterOnly,
        Case::Duplicate,
    ] {
        let profile = ReleaseProfile::load(&release_toml()).unwrap();
        let pinned = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let payload = saved_player_records_payload(
            &NET_ID_HEX.to_ascii_lowercase(),
            3,
            &[70_001],
            &[],
            !matches!(case, Case::CharacterOnly),
        );
        let mut bound = network::bind(&NetworkConfig {
            release_profile: Some(release_toml()),
            ..enabled(0)
        })
        .unwrap()
        .unwrap();
        bound
            .lab
            .enable_saved_player_controllers(
                prospect::saved_player_controllers_from_payload(&payload).unwrap(),
            )
            .unwrap();
        bound
            .lab
            .seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        bound
            .lab
            .enable_returning_characters(
                prospect::saved_player_characters_from_payload(&payload).unwrap(),
            )
            .unwrap();
        if matches!(case, Case::Duplicate) {
            bound
                .lab
                .enable_saved_player_controllers(Vec::new())
                .unwrap();
        }
        let plan = bound
            .saved_managers
            .iter()
            .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
            .unwrap()
            .1
            .clone();
        let plan = if matches!(case, Case::Duplicate) {
            plan.with_player_history(&[PlayerHistoryEntry {
                user_id: NET_ID_HEX.to_ascii_lowercase().encode_utf16().collect(),
                chr_slot: 3,
                cached_character_name: "old-cached-name".encode_utf16().collect(),
            }])
            .unwrap()
        } else {
            plan
        };
        let original = plan.values.get(&PLAYER_HISTORY_HANDLE).cloned();
        let channel = bound
            .lab
            .add_manager_open(ManagerSlot::PlayerHistory, plan)
            .unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, bound.lab).unwrap();
        let ((client, replies), _) = with_server(&mut app, move || {
            let (mut client, _) = join_pinned_open(address, pinned, 32);
            let replies = exchange_profiles(
                &mut client,
                engine,
                1,
                if matches!(case, Case::OtherSlot) {
                    4
                } else {
                    3
                },
            );
            (client, replies)
        });
        let append = matches!(case, Case::OtherSlot | Case::CharacterOnly);
        assert_eq!(
            tracker_histories(&profile, channel, &replies, false).len(),
            usize::from(append),
            "{case:?}"
        );
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(
            (
                stats.player_history_appends,
                stats.player_history_duplicates,
                stats.player_history_errors
            ),
            (
                u64::from(append),
                u64::from(matches!(case, Case::Duplicate)),
                0
            ),
            "{case:?}"
        );
        let status = counts(&app);
        assert_eq!(
            (
                status.player_history_appends,
                status.player_history_duplicates,
                status.player_history_errors
            ),
            (
                stats.player_history_appends,
                stats.player_history_duplicates,
                stats.player_history_errors
            )
        );
        assert_eq!(status.joined, 1);
        if matches!(case, Case::CharacterOnly) {
            assert_eq!(
                stats.returning_pawns_restored, 1,
                "C026 does not choose the C025 path"
            );
        }
        let ((later, opens), _) =
            with_server(&mut app, move || join_pinned_open(address, pinned, 32));
        if matches!(case, Case::Duplicate) {
            assert_eq!(
                tracker_histories(&profile, channel, &opens, true),
                [original.unwrap()]
            );
        }
        if matches!(case, Case::Controller) {
            assert!(tracker_histories(&profile, channel, &opens, true).is_empty());
        }
        with_server(&mut app, move || {
            client.close().unwrap();
            later.close().unwrap();
        });
    }
}

#[test]
fn oversized_initial_history_is_rejected_before_registration() {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        manager_open::{ManagerSlot, compose_manager_open},
        prospect_info::PlayerHistoryEntry,
        rep_layout::RepLayoutLimits,
        session_open::{ConnectionExports, NetGuidCache},
    };
    let mut bound = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    })
    .unwrap()
    .unwrap();
    let template = bound
        .saved_managers
        .iter()
        .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
        .unwrap()
        .1
        .clone();
    let plan = template
        .clone()
        .with_player_history(&vec![
            PlayerHistoryEntry {
                user_id: Vec::new(),
                chr_slot: 0,
                cached_character_name: Vec::new(),
            };
            usize::from(
                RepLayoutLimits::default().max_array_elements
            )
        ])
        .unwrap();
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let error = compose_manager_open(
            &mut NetGuidCache::new(),
            &mut ConnectionExports::new(),
            &plan,
            ManagerSlot::PlayerHistory.key(),
            9,
            order,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("property stream exceeds the entry limit"));
    }
    let before = bound.lab.manager_open_count();
    let error = bound
        .lab
        .add_manager_open(ManagerSlot::PlayerHistory, plan)
        .unwrap_err();
    assert!(format!("{error:#}").contains("manager open content cannot be encoded"));
    assert_eq!(bound.lab.manager_open_count(), before);
    assert_eq!(bound.lab.peer_count(), 0);
    assert!(bound.lab.claimed_actor_uids().is_empty());
    assert_eq!(bound.lab.stats().manager_open_errors, 0);
    assert_eq!(bound.lab.stats().peers_failed, 0);
    assert_eq!(
        bound
            .lab
            .add_manager_open(ManagerSlot::PlayerHistory, template)
            .unwrap(),
        9
    );
}

#[test]
fn history_bounds_count_errors_and_keep_the_completed_session() {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        manager_open::{ManagerSlot, compose_manager_open},
        prospect_info::PlayerHistoryEntry,
        rep_layout::RepLayoutLimits,
        session_open::{ConnectionExports, NetGuidCache},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let mut bound = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    })
    .unwrap()
    .unwrap();
    // The open also budgets two roles, two component references and History.
    // This initial plan fits; one more entry fails full-open composition.
    let count = (RepLayoutLimits::default().max_entries - 5) / 3;
    let entries: Vec<_> = (0..count)
        .map(|index| PlayerHistoryEntry {
            user_id: format!("saved-{index}").encode_utf16().collect(),
            chr_slot: 0,
            cached_character_name: Vec::new(),
        })
        .collect();
    let plan = bound
        .saved_managers
        .iter()
        .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
        .unwrap()
        .1
        .clone()
        .with_player_history(&entries)
        .unwrap();
    for order in [ByteOrder::Little, ByteOrder::Big] {
        compose_manager_open(
            &mut NetGuidCache::new(),
            &mut ConnectionExports::new(),
            &plan,
            ManagerSlot::PlayerHistory.key(),
            9,
            order,
        )
        .unwrap();
    }
    let channel = bound
        .lab
        .add_manager_open(ManagerSlot::PlayerHistory, plan)
        .unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, bound.lab).unwrap();
    let ((client, replies), _) = with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 32);
        let replies = exchange_profiles(&mut client, engine, 3, 3);
        (client, replies)
    });
    assert!(tracker_histories(&profile, channel, &replies, false).is_empty());
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (
            stats.player_history_appends,
            stats.player_history_duplicates,
            stats.player_history_errors
        ),
        (0, 0, 1)
    );
    assert_eq!(stats.players_initialised, 1);
    let status = counts(&app);
    assert_eq!(status.player_history_errors, stats.player_history_errors);
    assert_eq!(status.joined, 1);
    with_server(&mut app, move || client.close().unwrap());
}

#[test]
fn production_run_installs_history_and_loads_c025_or_uses_the_new_player_path() {
    use icarus_bevy::{
        persistence::SnapshotStore,
        preservation::{PreserveLimits, PreservedSection},
    };
    for (saved, returning) in [(false, false), (true, true), (true, false)] {
        let profile = ReleaseProfile::load(&release_toml()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let config = pinned_server_config(directory.path(), &release_toml());
        let state = directory.path().join("state");
        if saved {
            let payload = if returning {
                saved_player_records_payload(
                    &NET_ID_HEX.to_ascii_lowercase(),
                    3,
                    &[70_001],
                    &[],
                    true,
                )
            } else {
                // Without a version, staging retains no players. Empty lists
                // must still permit a new player.
                uid_save_payload(&[])
            };
            let preserved =
                PreservedSection::from_inner_payload(&payload, PreserveLimits::default()).unwrap();
            let mut store = SnapshotStore::open(&state).unwrap();
            store
                .save(&WorldSnapshot {
                    schema_version: icarus_bevy::simulation::SNAPSHOT_SCHEMA_REFERENCED,
                    preserved_prospect: Some(preserved.into()),
                    ..WorldSnapshot::default()
                })
                .unwrap();
        }
        let mut server = spawn_run(&config, &state);
        let (address, _) = listening_address(&mut server);
        let (mut client, _) = join_pinned_open(address, profile.pin.network_checksum, 32);
        let replies = exchange_profiles(&mut client, profile.engine_network_version, 9, 3);
        // Three bound managers occupy 6..8; the empty tracker follows at 9.
        assert_eq!(
            tracker_histories(&profile, 9, &replies, false).len(),
            usize::from(!returning)
        );
        client.close().unwrap();
        sigterm(&server);
        assert!(server.wait_exit().success());
        let stopped = server.event("stopped");
        assert_eq!(
            stopped["sessions"]["player_history_appends"],
            u64::from(!returning)
        );
        assert_eq!(stopped["sessions"]["player_history_errors"], 0);
        assert_eq!(stopped["sessions"]["player_history_duplicates"], 0);
    }
}

#[test]
fn pinned_run_refuses_partial_player_readback_before_listening() {
    use icarus_bevy::{
        persistence::SnapshotStore,
        preservation::{PreserveLimits, PreservedSection},
        prospect::{saved_actor_uids_from_payload, saved_players_from_payload},
    };
    use scalar::{Tag, units};

    let bad = [Tag::text("Health", "StrProperty", &units("PrivateHealth"))];
    let payload = player_payload(
        "PrivateAccount",
        3,
        [
            (true, 70_000, &[][..]),
            (false, 70_001, &[][..]),
            (false, 70_002, &bad[..]),
        ]
        .into_iter(),
    );
    assert_eq!(saved_actor_uids_from_payload(&payload).unwrap().len(), 3);
    let players = saved_players_from_payload(&payload).unwrap();
    assert_eq!(players.controllers.unwrap().len(), 1);
    assert!(players.characters.is_err());

    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let state = directory.path().join("state");
    let section =
        PreservedSection::from_inner_payload(&payload, PreserveLimits::default()).unwrap();
    let snapshot = WorldSnapshot {
        schema_version: icarus_bevy::simulation::SNAPSHOT_SCHEMA_REFERENCED,
        preserved_prospect: Some(section.into()),
        ..WorldSnapshot::default()
    };
    SnapshotStore::open(&state)
        .unwrap()
        .save_new(&snapshot)
        .unwrap();
    let before = fs::read(state.join("manifest.json")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("run")
        .arg("--config")
        .arg(config)
        .args(["--compressed", "--max-ticks", "1", "--data-dir"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let logs = String::from_utf8_lossy(&result.stderr);
    assert!(logs.contains("saved player readback failed"));
    for absent in [
        "network_listening",
        "saved_player_controllers_loaded",
        "save_committed",
        "Private",
    ] {
        assert!(!logs.contains(absent));
    }
    assert_eq!(fs::read(state.join("manifest.json")).unwrap(), before);
    let loaded = SnapshotStore::open_existing(&state)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.snapshot, snapshot);
}

/// Decode all non-open pawn bunches, including the UID update, in wire order.
fn pawn_property_updates(
    profile: &ReleaseProfile,
    datagrams: &[Vec<u8>],
) -> Vec<Vec<DecodedPawnBlock>> {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, BlockTarget, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        pawn_open::PAWN_CHANNEL_INDEX,
        peer_lab::PeerLabAdmission,
        rep_layout::{RepLayoutCodec, read_rep_properties},
    };
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let codec = RepLayoutCodec {
        actor: ActorChannelCodec {
            engine_net_version: profile.engine_network_version,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: Default::default(),
        },
        checksums: false,
        limits: Default::default(),
    };
    let mut updates = Vec::new();
    for bytes in datagrams {
        let packet = read_packet(
            bytes,
            &PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
        )
        .unwrap();
        for bunch in packet.bunches {
            if bunch.header.channel_index != PAWN_CHANNEL_INDEX || bunch.header.open {
                continue;
            }
            assert!(bunch.header.reliable);
            assert!(!bunch.header.partial);
            assert!(!bunch.header.has_package_map_exports);
            let mut reader = bunch.payload.reader();
            let body = read_actor_bunch_body(&mut reader, false, &codec.actor).unwrap();
            assert!(reader.at_end());
            assert!(body.spawn.is_none());
            updates.push(
                body.blocks
                    .into_iter()
                    .map(|block| {
                        assert!(block.has_rep_layout);
                        let layout = if block.target == BlockTarget::Actor {
                            &plan.layout
                        } else {
                            &plan.content.character_state_layout
                        };
                        let mut reader = block.payload.reader();
                        let properties = read_rep_properties(&mut reader, layout, &codec).unwrap();
                        assert!(reader.at_end());
                        (
                            block.target,
                            properties
                                .entries
                                .into_iter()
                                .map(|entry| (entry.handle, entry.value))
                                .collect(),
                        )
                    })
                    .collect(),
            );
        }
    }
    updates
}

#[test]
fn returning_pawns_send_supported_saved_content_after_the_uid() {
    use icarus_bevy::{
        experimental::{
            actor_channel::{BlockTarget, CompressedRotator, SubObjectClass},
            pawn_open::{character_state_handle as h, handle},
            recorders::SavedStomachContent,
            rep_layout::{PropertyStream, RepArray, RepEntry, RepValue},
        },
        prospect,
    };
    use scalar::{Tag, units};
    use std::collections::BTreeMap;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        Full,
        Dead,
        Unrecorded,
        NoPak,
        Stomach,
        Omitted,
        RestoreError,
        MissingStomach,
        FramingError,
    }
    for case in [
        Case::Full,
        Case::Dead,
        Case::Unrecorded,
        Case::NoPak,
        Case::Stomach,
        Case::Omitted,
        Case::RestoreError,
        Case::MissingStomach,
        Case::FramingError,
    ] {
        let profile = ReleaseProfile::load(&release_toml()).unwrap();
        let pinned = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let float3 = |name, kind, values: [f32; 3]| {
            Tag::structure(
                name,
                kind,
                values.into_iter().flat_map(f32::to_le_bytes).collect(),
            )
        };
        let mut state = vec![
            float3("Location", "Vector", [123.0, -456.0, 789.0]),
            float3("Rotation", "Rotator", [0.0, 90.0, 0.0]),
            Tag::integer("RespawnCount", 2),
            Tag::boolean("HasGrantedLoadout", true),
        ];
        if case != Case::Unrecorded {
            state.extend([
                Tag::integer("Health", 125),
                Tag::integer("OxygenLevel", 900),
                Tag::integer("WaterLevel", -4),
                Tag::integer("FoodLevel", 50),
                Tag::integer("RadiationLevel", 900),
                Tag::array(
                    "CosmeticArmourOverrides",
                    "NameProperty",
                    [
                        4_i32.to_le_bytes().to_vec(),
                        scalar::string("Armour_Head_A"),
                        scalar::string("Missing"),
                        scalar::string("Armour_Head_A"),
                        scalar::string("Armour_Chest_B"),
                    ]
                    .concat(),
                ),
            ]);
        }
        if case == Case::Dead {
            state.push(Tag::boolean("bIsAlive", false));
        }
        if case == Case::Omitted {
            state.remove(0);
        }
        let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &state);
        let directory = tempfile::tempdir().unwrap();
        let pak = directory.path().join("data.pak");
        let rows: Vec<_> = if case == Case::FramingError {
            (0..1_024)
                .map(|row| format!("AuthoredArmour_{row}"))
                .collect()
        } else {
            ["Armour_Chest_B", "Meat_Cooked", "Armour_Head_A"]
                .map(str::to_owned)
                .to_vec()
        };
        fs::write(
            &pak,
            pak_writer::official_pak(&[
                (
                    "Flags/D_SessionFlags.json",
                    pak_writer::table_json(&["Flag_A"]),
                ),
                (
                    "Items/D_ItemsStatic.json",
                    pak_writer::table_json(&rows.iter().map(String::as_str).collect::<Vec<_>>()),
                ),
            ]),
        )
        .unwrap();
        let profile_path = if case == Case::MissingStomach {
            let path = directory.path().join("release.toml");
            // The tracked profile with an authored pawn that has no stomach.
            let mut profile: toml::Table =
                fs::read_to_string(release_toml()).unwrap().parse().unwrap();
            let pawn: toml::Table = r#"
layout_version = "legacy"
archetype = [{ path = "Default__P_C", checksum = 1 }, { path = "/Game/P", checksum = 0 }]
components = [{ name = "S", checksum = 2 }, { name = "I", checksum = 3 }, { name = "A", checksum = 4 }]
stat_container = "S"
inventory_component = "I"
actor_state = "A"
inventory_class = [{ path = "Bag", checksum = 9 }, { path = "/Script/P", checksum = 0 }]
"#
            .parse()
            .unwrap();
            profile.insert("pawn".to_owned(), toml::Value::Table(pawn));
            fs::write(&path, toml::to_string(&profile).unwrap()).unwrap();
            path
        } else {
            release_toml()
        };
        let config = NetworkConfig {
            release_profile: Some(profile_path),
            authored_gameplay: (case != Case::NoPak).then(|| pak_writer::authored_gameplay(&pak)),
            data_pak: (case != Case::NoPak).then_some(pak),
            ..enabled(0)
        };
        let mut lab = network::bind(&config).unwrap().unwrap().lab;
        lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
        if case == Case::Stomach || case == Case::NoPak {
            characters[0]
                .state
                .stomach_contents
                .push(SavedStomachContent {
                    food_row_name: units("Meat_Cooked"),
                    modifier_name: units("AuthoredModifier"),
                });
        }
        if case == Case::RestoreError {
            characters[0].state.rotation = Some([f32::NAN, 0.0, 0.0]);
        }
        if case == Case::FramingError {
            characters[0].state.cosmetic_armour_overrides =
                rows.iter().map(|row| units(row)).collect();
        }
        lab.enable_returning_characters(characters).unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let ((client, reply), _) = with_server(&mut app, move || {
            let (mut client, _) = join_pinned_open(address, pinned, 7);
            let reply = exchange_profiles(&mut client, engine, 3, 3);
            (client, reply)
        });
        assert_eq!(pawn_uid_update(&profile, &reply), Some(70_001), "{case:?}");
        let updates = pawn_property_updates(&profile, &reply);
        assert_eq!(updates[0].len(), 1);
        assert_eq!(
            updates[0][0],
            (
                BlockTarget::Actor,
                BTreeMap::from([(handle::ICARUS_UID, RepValue::Int(70_001))])
            )
        );
        // An omitted placement restores as zero (F-963) and Location is never sent.
        // Restored stomach entries are dropped from an update that still goes.
        let gap = case == Case::Dead;
        let error = matches!(
            case,
            Case::RestoreError | Case::MissingStomach | Case::FramingError
        );
        let sent = !gap && !error;
        assert_eq!(updates.len(), 1 + usize::from(sent), "{case:?}");
        if sent {
            let mut pawn = BTreeMap::from([
                (
                    handle::REPLICATED_CONTROL_ROTATION,
                    RepValue::Rotator(CompressedRotator::from_degrees(0.0, 90.0, 0.0).unwrap()),
                ),
                (handle::RESPAWN_COUNT, RepValue::Int(2)),
                (handle::HAS_GRANTED_LOADOUT, RepValue::Bool(true)),
            ]);
            if matches!(case, Case::Full | Case::Omitted | Case::Stomach) {
                pawn.insert(
                    handle::COSMETIC_ARMOUR_OVERRIDES,
                    RepValue::DynamicArray(RepArray {
                        count: 2,
                        stream: PropertyStream {
                            entries: [2, 0]
                                .into_iter()
                                .zip(1..)
                                .map(|(row, handle)| RepEntry {
                                    handle,
                                    value: RepValue::UInt16(row),
                                    checksum: None,
                                })
                                .collect(),
                            terminator_checksum: None,
                        },
                    }),
                );
            }
            let version = profile.pawn.as_ref().unwrap().layout_version;
            let wire_pawn = pawn
                .into_iter()
                .map(|(handle, value)| (version.wire_handle(handle).unwrap(), value))
                .collect();
            assert_eq!(updates[1][0], (BlockTarget::Actor, wire_pawn));
            // ActorState always carries the profile's XP as TotalExperience
            // (F-990); unrecorded levels add nothing else.
            assert_eq!(updates[1].len(), 2);
            let BlockTarget::SubObject { object, class } = &updates[1][1].0 else {
                panic!("ActorState block");
            };
            assert_ne!(object.guid, 0);
            assert_eq!(*class, SubObjectClass::StablyNamed);
            let mut expected = BTreeMap::from([(h::TOTAL_EXPERIENCE, RepValue::Int(41))]);
            if case != Case::Unrecorded {
                expected.extend([
                    (h::WATER, RepValue::Int(0)),
                    (h::FOOD, RepValue::Int(50)),
                    (h::RADIATION, RepValue::Int(900)),
                ]);
                if case != Case::NoPak {
                    expected.insert(h::HEALTH, RepValue::Int(125));
                }
                // No pak: health clamps to the lab maximum (already 100).
                expected.insert(h::CURRENT_ALIVE_STATE, RepValue::Enum(0));
            }
            assert_eq!(updates[1][1].1, expected);
        }
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(stats.returning_pawns_restored, 1);
        assert_eq!(stats.returning_pawn_errors, 0);
        assert_eq!(
            (
                stats.returning_pawn_updates_sent,
                stats.returning_pawn_update_gaps,
                stats.returning_pawn_update_errors
            ),
            (u64::from(sent), u64::from(gap), u64::from(error)),
            "{case:?}"
        );
        assert_eq!(
            stats.returning_pawn_stomach_entries_dropped,
            u64::from(case == Case::Stomach),
            "{case:?}"
        );
        let counts = counts(&app);
        assert_eq!(counts.joined, 1, "gap/error keeps the session");
        assert_eq!(
            counts.returning_pawn_stomach_entries_dropped,
            stats.returning_pawn_stomach_entries_dropped
        );
        assert_eq!(
            (
                counts.returning_pawn_updates_sent,
                counts.returning_pawn_update_gaps,
                counts.returning_pawn_update_errors
            ),
            (
                stats.returning_pawn_updates_sent,
                stats.returning_pawn_update_gaps,
                stats.returning_pawn_update_errors
            )
        );
        let status = serde_json::to_string(&counts).unwrap();
        let debug = format!("{:?}", app.world().resource::<PeerLab>());
        for text in [&status, &debug] {
            for private in [NET_ID_HEX, "Armour_Head_A", "AuthoredModifier", "70001"] {
                assert!(!text.contains(private));
            }
        }
        with_server(&mut app, move || client.close().unwrap());
    }
}

#[test]
fn returning_pawns_retake_their_saved_uid_once_per_live_session() {
    use icarus_bevy::{actor_uids::FIRST_NATIVE_OBJECT_ID, prospect};
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    // The probe logs in with NET_ID_HEX; the saved ID differs only in ASCII case.
    let payload = returning_character_payload(&NET_ID_HEX.to_ascii_lowercase(), 3, 70_001);
    let network = NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    };
    let mut lab = network::bind(&network).unwrap().unwrap().lab;
    lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    let characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
    assert_eq!(characters.len(), 1);
    lab.enable_returning_characters(characters).unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let claimed = |app: &App| {
        let mut uids = app
            .world()
            .resource::<PeerLab>()
            .claimed_actor_uids()
            .to_vec();
        uids.sort_unstable();
        uids
    };
    assert_eq!(claimed(&app), [70_001]);

    // The profile's slot controls restore, even when Begin requested another slot.
    let ((first, first_open, unmatched), _) = with_server(&mut app, move || {
        let (mut client, bytes) = join_pinned_open(address, pinned, 7);
        let unmatched = exchange_profiles(&mut client, engine, 3, 5);
        (client, bytes, unmatched)
    });
    assert_eq!(
        sent_pawn_uid(&profile, &first_open),
        Some(FIRST_NATIVE_OBJECT_ID)
    );
    assert_eq!(pawn_uid_update(&profile, &unmatched), None);
    assert!(pawn_property_updates(&profile, &unmatched).is_empty());
    assert_eq!(counts(&app).returning_pawn_updates_sent, 0);
    assert_eq!(counts(&app).returning_pawn_update_gaps, 0);
    assert_eq!(counts(&app).returning_pawn_update_errors, 0);
    let ((second, second_open, restored, first), _) = with_server(&mut app, move || {
        let (mut client, bytes) = join_pinned_open(address, pinned, 7);
        let (restored, mut others) =
            exchange_profiles_servicing(&mut client, engine, 5, 3, vec![first]);
        (client, bytes, restored, others.pop().unwrap())
    });
    assert_eq!(
        sent_pawn_uid(&profile, &second_open),
        Some(FIRST_NATIVE_OBJECT_ID + 1)
    );
    assert_eq!(pawn_uid_update(&profile, &restored), Some(70_001));
    assert_eq!(claimed(&app), [FIRST_NATIVE_OBJECT_ID, 70_001]);
    {
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(
            (
                stats.returning_pawns_restored,
                stats.returning_pawns_unmatched
            ),
            (1, 1)
        );
        assert_eq!(stats.returning_pawn_errors, 0);
    }

    // A live session holds the character; another session with the same
    // login cannot take it again.
    let ((third, third_reply, first, second), _) = with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 7);
        let (reply, mut others) =
            exchange_profiles_servicing(&mut client, engine, 3, 3, vec![first, second]);
        let second = others.pop().unwrap();
        (client, reply, others.pop().unwrap(), second)
    });
    assert_eq!(pawn_uid_update(&profile, &third_reply), None);
    assert_eq!(
        app.world()
            .resource::<PeerLab>()
            .stats()
            .returning_pawns_unmatched,
        2
    );

    // Closing keeps the saved UID claimed for its record and frees the
    // character for the next session.
    with_server(&mut app, move || {
        second.close().unwrap();
        third.close().unwrap();
    });
    assert_eq!(claimed(&app), [FIRST_NATIVE_OBJECT_ID, 70_001]);
    let ((fourth, reply, first), _) = with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 7);
        let (reply, mut others) =
            exchange_profiles_servicing(&mut client, engine, 3, 3, vec![first]);
        (client, reply, others.pop().unwrap())
    });
    assert_eq!(pawn_uid_update(&profile, &reply), Some(70_001));
    assert_eq!(
        app.world()
            .resource::<PeerLab>()
            .stats()
            .returning_pawns_restored,
        2
    );
    with_server(&mut app, move || {
        first.close().unwrap();
        fourth.close().unwrap();
    });
    assert_eq!(claimed(&app), [70_001]);
}

#[test]
fn returning_characters_need_a_staged_save_and_actor_uids() {
    use icarus_bevy::prospect;
    // Version 0 drops every recorder; an unregistered class does not stage.
    let legacy = uid_save_payload(&[vec![scalar::Tag::integer("IcarusActorGUID", 5)]]);
    assert!(
        prospect::saved_player_characters_from_payload(&legacy)
            .unwrap()
            .is_empty()
    );
    let known = b"PlayerStateRecorderComponent".to_vec();
    let unknown = b"PlayerStateRecorderComponenX".to_vec();
    let mut unstaged = returning_character_payload("someone", 0, 9);
    let at = unstaged
        .windows(known.len())
        .position(|window| window == known.as_slice())
        .unwrap();
    unstaged[at..at + known.len()].copy_from_slice(&unknown);
    assert!(prospect::saved_player_characters_from_payload(&unstaged).is_err());
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let mut bare = PeerLab::bind(
        0,
        network::peer_lab_config(&enabled(0)).with_release_profile(&profile),
    )
    .unwrap();
    assert!(bare.enable_returning_characters(Vec::new()).is_err());
}

#[test]
fn returning_pawns_never_share_a_saved_uid_across_duplicate_records() {
    use icarus_bevy::prospect;
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    // Two saved records for one character share a UID; a third has its own.
    let payload = returning_characters_payload(NET_ID_HEX, 3, &[70_001, 70_001, 70_002]);
    let network = NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    };
    let mut lab = network::bind(&network).unwrap().unwrap().lab;
    lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    lab.enable_returning_characters(
        prospect::saved_player_characters_from_payload(&payload).unwrap(),
    )
    .unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let mut updates = Vec::new();
    let mut clients = Vec::new();
    for _ in 0..3 {
        let ((client, reply, others), _) = with_server(&mut app, move || {
            let (mut client, _) = join_pinned_open(address, pinned, 7);
            let (reply, others) = exchange_profiles_servicing(&mut client, engine, 3, 3, clients);
            (client, reply, others)
        });
        clients = others;
        updates.push(pawn_uid_update(&profile, &reply));
        clients.push(client);
    }
    // The duplicate of a held UID is skipped; the distinct record is used.
    assert_eq!(updates, [Some(70_001), Some(70_002), None]);
    let mut claimed = app
        .world()
        .resource::<PeerLab>()
        .claimed_actor_uids()
        .to_vec();
    claimed.sort_unstable();
    claimed.dedup();
    assert_eq!(
        claimed.len(),
        app.world().resource::<PeerLab>().claimed_actor_uids().len(),
        "no UID is claimed twice"
    );
    assert!(claimed.contains(&70_001) && claimed.contains(&70_002));
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (
            stats.returning_pawns_restored,
            stats.returning_pawns_unmatched
        ),
        (2, 1)
    );
    with_server(&mut app, move || {
        for client in clients {
            client.close().unwrap();
        }
    });
}

/// The initialising probe's synthetic NULL-type login text; its saved
/// character carries exactly this PlayerID.
const PLAYER_TEXT: &str = "IcarusProbe-Player-7c1F";

#[test]
fn the_initialising_probe_login_id_decodes_to_its_exact_text() {
    use icarus_bevy::experimental::{
        admission::{check_unique_net_id_compatible, unique_net_id_is_valid},
        control_messages::{Decoded, encode_control_message, read_control_messages},
        packet::BitReader,
        peer_lab::PeerLabAdmission,
        probe_initialise::player_unique_net_id,
        session_open::replicated_unique_net_id,
    };
    let admission = PeerLabAdmission::default();
    // A decimal Steam-like text stays text: it is never sent as encoded hex.
    for text in [PLAYER_TEXT, "76561190000000042"] {
        let login = ControlMessage::Login {
            response: ArchiveText::text("0").unwrap(),
            url: ArchiveText::text("?Name=IcarusProbe").unwrap(),
            unique_net_id: player_unique_net_id(text).unwrap(),
            platform: ArchiveText::text("").unwrap(),
        };
        let codec = ControlCodec::default();
        let bytes = encode_control_message(&login, &codec).unwrap();
        let decoded = read_control_messages(
            &mut BitReader::new(&bytes, bytes.len() * 8).unwrap(),
            &codec,
        )
        .unwrap();
        let [Decoded::Message(ControlMessage::Login { unique_net_id, .. })] = decoded.as_slice()
        else {
            panic!("one Login")
        };
        assert_eq!(
            unique_net_id.kind,
            NetIdType::Named(ArchiveText::text("NULL").unwrap())
        );
        let NetIdValue::Text(value) = &unique_net_id.value else {
            panic!("a text id")
        };
        assert_eq!(value.units(), text.encode_utf16().collect::<Vec<_>>());
        assert!(unique_net_id_is_valid(unique_net_id));
        check_unique_net_id_compatible(
            unique_net_id,
            admission.default_subsystem,
            admission.compatible_subsystems,
            admission.indexed_subsystems,
        )
        .unwrap();
        // Replicated by NULL's index with the text unchanged.
        let replicated = replicated_unique_net_id(unique_net_id, admission.indexed_subsystems);
        assert_eq!(replicated.kind, NetIdType::Indexed(1));
        assert_eq!(replicated.value, unique_net_id.value);
    }
    assert!(player_unique_net_id("").is_err());
}

#[test]
fn the_initialiser_finds_a_player_controller_open_on_any_channel() {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        packet::{Packet, PacketHeader},
        peer_lab::PeerLabAdmission,
        probe_initialise::{ActorChannelTracker, initialise_codec},
        sequencing::{
            MAX_CONSTRUCTED_PARTIAL_BUNCH_BYTES, max_single_bunch_size_bits, split_outgoing_bunch,
        },
        session_open::{ConnectionExports, NetGuidCache, compose_player_controller_open},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let mut plan = profile
        .player_controller_open_plan(PeerLabAdmission::default().map_url, network::SPAWN_LOCATION)
        .unwrap()
        .unwrap();
    plan.channel_index = 37;
    let mut cache = NetGuidCache::new();
    cache.register_level(&plan.profile.level);
    let open = compose_player_controller_open(
        &mut cache,
        &mut ConnectionExports::new(),
        &plan,
        0,
        ByteOrder::Little,
    )
    .unwrap();
    // The incoming reliable seed wraps: the parts carry 0 and 1.
    let seed = 1023;
    let mut bunch = open.bunch.clone();
    bunch.header.reliable_sequence_raw = Some(0);
    let parts = split_outgoing_bunch(
        &bunch,
        std::slice::from_ref(&open.exports),
        max_single_bunch_size_bits(1024, 2).unwrap(),
        Some(MAX_CONSTRUCTED_PARTIAL_BUNCH_BYTES),
    )
    .unwrap();
    assert_eq!(parts.len(), 2, "exports, then the body");
    let packet = |sequence, part: &icarus_bevy::experimental::packet::Bunch| Packet {
        magic: 0,
        header: PacketHeader {
            sequence,
            acked_sequence: 0,
            history: vec![0],
        },
        info: None,
        bunches: vec![part.clone()],
    };
    let mut tracker = ActorChannelTracker::new(
        PacketConfig {
            receiver: PacketReceiver::Client,
            ..probe_config().packet
        },
        initialise_codec(profile.engine_network_version).actor,
        seed,
    );
    let mut notes = Vec::new();
    // The body arrives first and waits for the export part.
    assert!(
        tracker
            .feed_packet(packet(10, &parts[1]), &mut notes)
            .is_empty()
    );
    let complete = tracker.feed_packet(packet(11, &parts[0]), &mut notes);
    assert!(notes.is_empty(), "{notes:?}");
    let [open_bunch] = complete.as_slice() else {
        panic!("one complete open")
    };
    assert_eq!(
        (open_bunch.channel_index, open_bunch.open, open_bunch.parts),
        (37, true, 2)
    );
    assert_eq!(open_bunch.payload, open.bunch.payload);
    assert_eq!(
        tracker.open_archetype(open_bunch).unwrap().as_deref(),
        Some(
            "/Game/BP/Player/BP_IcarusPlayerControllerSurvival.Default__BP_IcarusPlayerControllerSurvival_C"
        )
    );
    // A resent part is dropped by reliable order.
    assert!(
        tracker
            .feed_packet(packet(12, &parts[0]), &mut notes)
            .is_empty()
    );
    assert_eq!(notes, ["channel 37: duplicate reliable bunch"]);
}

/// Join with the initialising probe's NULL-type text id and run its
/// initialisation until it completes, then two more windows. Returns the
/// client, the events without packet IDs, the notes and the datagrams of
/// those two windows.
fn initialise_player(
    server: SocketAddr,
    version: u32,
    engine: u32,
    slot: i32,
) -> (
    ProbeClient,
    Vec<Value>,
    std::collections::BTreeMap<String, u64>,
    Vec<Vec<u8>>,
) {
    use icarus_bevy::experimental::probe_initialise::{
        InitialiseConfig, PlayerInitialiser, player_unique_net_id,
    };
    let mut client = connect(server);
    let mut initialiser = PlayerInitialiser::new(
        &client,
        InitialiseConfig {
            chr_slot: slot,
            engine_net_version: engine,
        },
    );
    let report = client.hello(version, "").unwrap();
    client
        .send_control(
            &[ControlMessage::Login {
                response: ArchiveText::text("0").unwrap(),
                url: ArchiveText::text(&format!("?Name={NAME_SENTINEL}")).unwrap(),
                unique_net_id: player_unique_net_id(PLAYER_TEXT).unwrap(),
                platform: ArchiveText::text("").unwrap(),
            }],
            false,
        )
        .unwrap();
    let welcome = client.collect(Duration::from_secs(3), 1).unwrap();
    assert!(matches!(
        welcome.messages().collect::<Vec<_>>().as_slice(),
        [ControlMessage::Welcome { .. }]
    ));
    let mut events = Vec::new();
    for reply in report.replies.iter().chain(&welcome.replies) {
        events.extend(initialiser.on_reply(&mut client, reply).unwrap());
    }
    client
        .send_control(
            &[
                ControlMessage::Netspeed { rate: 100_000 },
                ControlMessage::Join,
            ],
            false,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut datagrams = Vec::new();
    let mut after = 0;
    while after < 2 {
        let complete = initialiser.is_complete();
        let collected = client.collect(Duration::from_millis(250), 64).unwrap();
        for reply in &collected.replies {
            if complete {
                datagrams.push(reply.bytes.clone());
            }
            events.extend(initialiser.on_reply(&mut client, reply).unwrap());
        }
        client.keepalive().unwrap();
        after += usize::from(initialiser.is_complete());
        assert!(
            Instant::now() < deadline,
            "incomplete: {:?} {:?}",
            initialiser.summary(),
            initialiser.notes()
        );
    }
    let events = events
        .iter()
        .map(|event| {
            let mut value = serde_json::to_value(event).unwrap();
            value.as_object_mut().unwrap().remove("packet_id");
            value
        })
        .collect();
    (client, events, initialiser.notes().clone(), datagrams)
}

#[test]
fn the_initialising_probe_restores_its_saved_character_through_the_native_exchange() {
    use icarus_bevy::{experimental::session_open::PLAYER_CONTROLLER_CHANNEL_INDEX, prospect};
    use serde_json::json;
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let payload = returning_character_payload(PLAYER_TEXT, 3, 70_001);
    let mut lab = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        ..enabled(0)
    })
    .unwrap()
    .unwrap()
    .lab;
    lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    lab.enable_returning_characters(
        prospect::saved_player_characters_from_payload(&payload).unwrap(),
    )
    .unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let ((client, events, notes, datagrams), _) = with_server(&mut app, move || {
        initialise_player(address, pinned, engine, 3)
    });
    assert_eq!(
        events,
        [
            json!({"event":"controller_channel", "channel":PLAYER_CONTROLLER_CHANNEL_INDEX,
                "archetype":"/Game/BP/Player/BP_IcarusPlayerControllerSurvival.Default__BP_IcarusPlayerControllerSurvival_C"}),
            json!({"event":"begin_sent", "channel":PLAYER_CONTROLLER_CHANNEL_INDEX, "chr_slot":3,
                "slot_sent":true}),
            json!({"event":"friends_list_sent", "channel":PLAYER_CONTROLLER_CHANNEL_INDEX}),
            json!({"event":"profile_request", "profile":"user", "requested_slot":null}),
            json!({"event":"profile_answered", "profile":"user", "chr_slot":null}),
            json!({"event":"profile_request", "profile":"character", "requested_slot":3}),
            json!({"event":"profile_answered", "profile":"character", "chr_slot":3}),
            json!({"event":"loadout_answered", "requested_slot":3}),
            json!({"event":"bestiary_answered"}),
            json!({"event":"associated_prospect", "requested_slot":3}),
        ]
    );
    // The only bunch the authored initialiser leaves unhandled is the one
    // controller possession property update (on by default, F-1074).
    assert_eq!(
        notes,
        std::collections::BTreeMap::from([("controller properties".to_owned(), 1)]),
    );
    // The native server completed: the pawn took the saved UID.
    assert_eq!(pawn_uid_update(&profile, &datagrams), Some(70_001));
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (stats.returning_pawns_restored, stats.returning_pawn_errors),
        (1, 0)
    );
    let status = counts(&app);
    assert_eq!(
        (status.joined, status.initialisation_slots_recorded),
        (1, 1)
    );
    assert_eq!(status.initialisation_calls_ignored, 0);
    with_server(&mut app, move || client.close().unwrap());
}

#[test]
fn returning_pawns_restore_their_saved_inventories_in_the_update() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, BlockTarget, SubObjectClass, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        pawn_open::PAWN_CHANNEL_INDEX,
        prospect_info::{SavedActorInventory, SavedItem},
        rep_layout::{RepLayoutCodec, RepValue, read_rep_properties},
    };
    use icarus_bevy::prospect;
    use scalar::units;
    let json = |value: serde_json::Value| serde_json::to_vec(&value).unwrap();
    // Hands (D_InventoryID 1) has three slots: Any, Any, Fists.
    let tables = vec![
        (
            "Inventory/D_InventoryInfo.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Unused", "StartingSlots": 4, "InventoryID": {"Value": "Undefined"}},
                {"Name": "Hands", "SlotTemplate": {"RowName": "Any"}, "StartingSlots": 3,
                 "InventoryID": {"Value": "Hands"},
                 "SlotOverrides": [{"Query": {"RowName": "Fists", "DataTableName": "D_TagQueries"}, "Location": 2}]},
                {"Name": "Bag", "SlotTemplate": {"RowName": "Any"}, "InventoryID": {"Value": "Bag"}},
            ]})),
        ),
        (
            "Inventory/D_InventoryID.json",
            pak_writer::table_json(&["Undefined", "Hands", "Bag"]),
        ),
        (
            "Tags/D_TagQueries.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Q0", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                // ALL() of no expressions: every item.
                {"Name": "Any", "Query": {"QueryTokenStream": [0, 1, 5, 0], "TagDictionary": []}},
                {"Name": "Fists", "Query": {"QueryTokenStream": [0, 1, 1, 1, 0],
                 "TagDictionary": [{"TagName": "Item.Fist"}]}},
                {"Name": "Any_Oxygen", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any_Food", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any_Water", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any_Weighable_Resource_Container", "Query": {"QueryTokenStream": [0, 1, 1, 1, 0],
                 "TagDictionary": [{"TagName": "Item.Container"}]}},
                {"Name": "Any_Bag", "Query": {"QueryTokenStream": [0, 1, 1, 1, 0],
                 "TagDictionary": [{"TagName": "Item.Bag"}]}},
            ]})),
        ),
        (
            "Items/D_Itemable.json",
            json(serde_json::json!({"Rows": [{"Name": "Item_Ore", "Weight": 10}]})),
        ),
        (
            "Items/D_ItemsStatic.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Ore", "Itemable": {"RowName": "Item_Ore"},
                 "Generated_Tags": {"GameplayTags": [{"TagName": "Item.Resource.Ore"}], "ParentTags": []}},
                {"Name": "Sword", "Durable": {"RowName": "Sword"},
                 "Generated_Tags": {"GameplayTags": [{"TagName": "Item.Weapon"}], "ParentTags": []}},
            ]})),
        ),
        (
            "Traits/D_Decayable.json",
            json(serde_json::json!({"Rows": []})),
        ),
        (
            "Traits/D_Equippable.json",
            json(serde_json::json!({"Rows": []})),
        ),
        (
            "Traits/D_Armour.json",
            json(serde_json::json!({"Rows": []})),
        ),
        (
            "Flags/D_SessionFlags.json",
            pak_writer::table_json(&["Flag_A"]),
        ),
    ];
    for gap in [false, true] {
        let profile = ReleaseProfile::load(&release_toml()).unwrap();
        let pinned = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &[]);
        let directory = tempfile::tempdir().unwrap();
        let pak = directory.path().join("data.pak");
        fs::write(&pak, pak_writer::official_pak(&tables)).unwrap();
        let mut lab = network::bind(&NetworkConfig {
            release_profile: Some(release_toml()),
            authored_gameplay: Some(pak_writer::authored_gameplay(&pak)),
            data_pak: Some(pak),
            ..enabled(0)
        })
        .unwrap()
        .unwrap()
        .lab;
        lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
        let item = |row: &str, dynamic: &[(i32, i32)]| SavedItem {
            location: 0,
            row_name: units(row),
            dynamic: dynamic.to_vec(),
            owner_lookup_id: -1,
            ..SavedItem::default()
        };
        // A durable item without its saved durability is a gap (F-976).
        characters[0].inventories = vec![SavedActorInventory {
            id: 1,
            items: vec![if gap {
                item("Sword", &[])
            } else {
                item("Ore", &[(7, 3)])
            }],
        }];
        lab.enable_returning_characters(characters).unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let ((_client, reply), _) = with_server(&mut app, move || {
            let (mut client, _) = join_pinned_open(address, pinned, 7);
            let reply = exchange_profiles(&mut client, engine, 3, 3);
            (client, reply)
        });
        // The restore update carries one class-named inventory block unless
        // the inventories meet a gap.
        let codec = ActorChannelCodec {
            engine_net_version: engine,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: Default::default(),
        };
        let inventory_blocks: Vec<_> = reply
            .iter()
            .flat_map(|bytes| {
                read_packet(
                    bytes,
                    &PacketConfig {
                        receiver: PacketReceiver::Client,
                        ..probe_config().packet
                    },
                )
                .unwrap()
                .bunches
            })
            .filter(|bunch| bunch.header.channel_index == PAWN_CHANNEL_INDEX && !bunch.header.open)
            .flat_map(|bunch| {
                assert!(!bunch.header.partial);
                read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec)
                    .unwrap()
                    .blocks
                    .into_iter()
                    .filter(|block| {
                        matches!(
                            block.target,
                            BlockTarget::SubObject {
                                class: SubObjectClass::Class(_),
                                ..
                            }
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(inventory_blocks.len(), usize::from(!gap));
        // Three ore of weight 10: the restored weight goes ahead of the
        // slots (F-982).
        if let Some(block) = inventory_blocks.first() {
            let plan = profile
                .pawn_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
                .unwrap()
                .unwrap();
            assert!(block.has_rep_layout);
            let properties = read_rep_properties(
                &mut block.payload.reader(),
                &plan.content.inventory_layout,
                &RepLayoutCodec {
                    actor: codec,
                    checksums: false,
                    limits: Default::default(),
                },
            )
            .unwrap();
            assert_eq!(properties.entries.len(), 1);
            assert_eq!(properties.entries[0].handle, 4);
            assert_eq!(properties.entries[0].value, RepValue::Int(30));
        }
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(
            (
                stats.returning_pawn_updates_sent,
                stats.returning_inventories_sent,
                stats.returning_inventory_gaps,
                stats.returning_pawn_update_errors,
            ),
            (1, u64::from(!gap), u64::from(gap), 0),
            "gap {gap}"
        );
        let counts = counts(&app);
        assert_eq!(
            (
                counts.returning_inventories_sent,
                counts.returning_inventory_gaps
            ),
            (u64::from(!gap), u64::from(gap))
        );
    }
}

#[test]
fn returning_pawns_restore_their_saved_modifiers_in_the_update() {
    use icarus_bevy::experimental::{
        modifier_restore::KNOWN_BEHAVIOURS, prospect_info::SavedModifierState,
    };
    use icarus_bevy::prospect;
    use scalar::units;
    let json = |value: serde_json::Value| serde_json::to_vec(&value).unwrap();
    let tables = vec![
        (
            "Items/D_ItemsStatic.json",
            json(serde_json::json!({"Rows": [{"Name": "Ore"}]})),
        ),
        (
            "Modifiers/D_ModifierStates.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Plain"},
                {"Name": "Unsaved", "SaveToDatabase": false},
                {"Name": "Other", "Behaviour": "/Game/Other.Other_C"},
                {"Name": "Drink", "Behaviour": KNOWN_BEHAVIOURS[2]},
            ]})),
        ),
        (
            "Flags/D_SessionFlags.json",
            pak_writer::table_json(&["Flag_A"]),
        ),
    ];
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &[]);
    let directory = tempfile::tempdir().unwrap();
    let pak = directory.path().join("data.pak");
    fs::write(&pak, pak_writer::official_pak(&tables)).unwrap();
    let mut lab = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        authored_gameplay: Some(pak_writer::authored_gameplay(&pak)),
        data_pak: Some(pak),
        ..enabled(0)
    })
    .unwrap()
    .unwrap()
    .lab;
    lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
    let modifier = |row: &str| SavedModifierState {
        row_name: units(row),
        time_remaining: 100.0,
        initial_lifetime: 300.0,
        duration_buff: 1.0,
        effectiveness: -1,
    };
    // A native and a Blueprint one restore; one is not saved and one names
    // an unobserved class.
    characters[0].modifiers = vec![
        modifier("Plain"),
        modifier("Unsaved"),
        modifier("Other"),
        modifier("Drink"),
    ];
    lab.enable_returning_characters(characters).unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 7);
        exchange_profiles(&mut client, engine, 3, 3);
    });
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (
            stats.returning_pawn_updates_sent,
            stats.returning_modifiers_sent,
            stats.returning_modifier_gaps,
            stats.returning_pawn_update_errors,
        ),
        (1, 2, 1, 0)
    );
    let counts = counts(&app);
    assert_eq!(
        (
            counts.returning_modifiers_sent,
            counts.returning_modifier_gaps
        ),
        (2, 1)
    );
}

/// Independently authored gameplay inputs shared by restored-stat coverage tests.
fn restored_stat_fixture_tables() -> Vec<(&'static str, Vec<u8>)> {
    let json = |value: serde_json::Value| serde_json::to_vec(&value).unwrap();
    let query = |name: &str, tag: &str| {
        serde_json::json!({"Name": name, "Query": {"QueryTokenStream": [0, 1, 1, 1, 0],
            "TagDictionary": [{"TagName": tag}]}})
    };
    let empty = || json(serde_json::json!({"Rows": []}));
    // Bag is the Equipment inventory, with one slot; a helmet adds 50 to
    // BaseMaximumHealth_+ (the starting grants give 250).
    vec![
        (
            "Inventory/D_InventoryInfo.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Unused", "StartingSlots": 4, "InventoryID": {"Value": "Undefined"}},
                {"Name": "Hands", "SlotTemplate": {"RowName": "Any"}, "StartingSlots": 3,
                 "InventoryID": {"Value": "Hands"}},
                {"Name": "Bag", "SlotTemplate": {"RowName": "Any"}, "StartingSlots": 1,
                 "InventoryID": {"Value": "Equipment"}},
            ]})),
        ),
        (
            "Inventory/D_InventoryID.json",
            pak_writer::table_json(&["Undefined", "Hands", "Equipment"]),
        ),
        (
            "Tags/D_TagQueries.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Q0", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any", "Query": {"QueryTokenStream": [0, 1, 5, 0], "TagDictionary": []}},
                {"Name": "Any_Oxygen", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any_Food", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                {"Name": "Any_Water", "Query": {"QueryTokenStream": [], "TagDictionary": []}},
                query("Any_Weighable_Resource_Container", "Item.Container"),
                query("Any_Bag", "Item.Bag"),
                query("Any_Tool", "Item.Tool"),
                query("Any_AnimalCorpse", "Harvest.Knife"),
                query("Any_Radar", "Item.Radar"),
                query("Any_Exotic", "Item.Meta.Resource"),
                query("Any_Extractor", "Item.Extractor"),
            ]})),
        ),
        (
            "Items/D_ItemsStatic.json",
            json(serde_json::json!({"Rows": [
                {"Name": "Helmet", "Itemable": {"RowName": "Item_Helmet"},
                 "Armour": {"RowName": "Plate_Head"},
                 "Generated_Tags": {"GameplayTags": [{"TagName": "Item.Armour"}], "ParentTags": []}},
            ]})),
        ),
        (
            "Items/D_Itemable.json",
            json(serde_json::json!({"Rows": [{"Name": "Item_Helmet", "Weight": 500}]})),
        ),
        (
            "Traits/D_Armour.json",
            json(serde_json::json!({"Rows": [{"Name": "Plate_Head",
                "ArmourStats": {"(Value=\"BaseMaximumHealth_+\")": 50}}]})),
        ),
        ("Armour/D_ArmourSets.json", empty()),
        ("Armour/D_ArmourSetBonus.json", empty()),
        ("Alterations/D_Alterations.json", empty()),
        (
            "Modifiers/D_ModifierStates.json",
            json(serde_json::json!({"Rows": [{"Name": "Overburdened"}]})),
        ),
        ("Traits/D_Decayable.json", empty()),
        ("Traits/D_Equippable.json", empty()),
        (
            "Flags/D_SessionFlags.json",
            pak_writer::table_json(&["Flag_A"]),
        ),
    ]
}

#[test]
fn returning_pawns_restore_their_stats_and_the_bounds_they_set() {
    returning_pawn_stat_bounds(true);
}

#[test]
fn returning_pawns_keep_authority_maxima_when_only_speed_stats_replicate() {
    returning_pawn_stat_bounds(false);
}

fn returning_pawn_stat_bounds(replicate_maxima: bool) {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, BlockTarget, SubObjectClass, read_actor_bunch_body},
        archive::ByteOrder,
        packet::read_packet,
        pawn_open::{PAWN_CHANNEL_INDEX, character_state_handle as h},
        prospect_info::{SavedActorInventory, SavedItem},
        rep_layout::{
            RepCommand, RepLayoutCodec, RepValue, StatPairRepState,
            player_character_state_rep_layout, read_rep_properties,
        },
        rep_rpc::{
            FAST_ARRAY_COUNT_CAP, FastArrayItem, FastArrayItemLayout, read_custom_delta_header,
            read_fast_array_delta, read_field_header,
        },
    };
    use icarus_bevy::prospect;
    use scalar::units;
    let mut tables = restored_stat_fixture_tables();
    let mut stat_table: serde_json::Value =
        serde_json::from_slice(&pak_writer::stats_json()).unwrap();
    let rows = stat_table["Rows"].as_array_mut().unwrap();
    rows.extend(
        ["MaximumOxygen_+", "MaximumWater_+", "MaximumFood_+"]
            .map(|name| serde_json::json!({"Name": name, "bIsReplicated": replicate_maxima})),
    );
    if !replicate_maxima {
        for row in rows {
            let name = row["Name"].as_str().unwrap();
            row["bIsReplicated"] =
                serde_json::json!(name == "MovementSpeed_+" || name == "SprintSpeed_+");
        }
    }
    tables.push((
        "Stats/D_Stats.json",
        serde_json::to_vec(&stat_table).unwrap(),
    ));
    let armour = tables
        .iter_mut()
        .find(|(path, _)| *path == "Traits/D_Armour.json")
        .unwrap();
    let mut armour_table: serde_json::Value = serde_json::from_slice(&armour.1).unwrap();
    for (name, value) in [
        ("BaseMaximumStamina_+", 25),
        ("BaseMaximumOxygen_+", 10),
        ("BaseMaximumWater_+", 20),
        ("BaseMaximumFood_+", 30),
    ] {
        armour_table["Rows"][0]["ArmourStats"][format!("(Value=\"{name}\")")] =
            serde_json::json!(value);
    }
    armour.1 = serde_json::to_vec(&armour_table).unwrap();
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &[]);
    let directory = tempfile::tempdir().unwrap();
    let pak = directory.path().join("data.pak");
    fs::write(&pak, pak_writer::official_pak(&tables)).unwrap();
    let mut lab = network::bind(&NetworkConfig {
        release_profile: Some(release_toml()),
        authored_gameplay: Some(pak_writer::authored_gameplay(&pak)),
        data_pak: Some(pak),
        ..enabled(0)
    })
    .unwrap()
    .unwrap()
    .lab;
    lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
        .unwrap();
    // No loaded world: no container inventories to link.
    lab.set_linked_inventories(std::collections::BTreeMap::new())
        .unwrap();
    let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
    characters[0].state.health = Some(999);
    characters[0].state.oxygen_level = Some(999);
    characters[0].state.water_level = Some(999);
    characters[0].state.food_level = Some(999);
    characters[0].inventories = vec![SavedActorInventory {
        id: 2,
        items: vec![SavedItem {
            location: 0,
            row_name: units("Helmet"),
            dynamic: vec![(7, 1)],
            owner_lookup_id: -1,
            ..SavedItem::default()
        }],
    }];
    lab.enable_returning_characters(characters).unwrap();
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let ((_client, reply), _) = with_server(&mut app, move || {
        let (mut client, _) = join_pinned_open(address, pinned, 7);
        let reply = exchange_profiles(&mut client, engine, 3, 3);
        (client, reply)
    });
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (
            stats.returning_pawn_updates_sent,
            stats.returning_stats_sent,
            stats.returning_stat_gaps,
            stats.returning_pawn_update_errors,
        ),
        (1, u64::from(replicate_maxima), 0, 0)
    );
    let codec = ActorChannelCodec {
        engine_net_version: engine,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: Default::default(),
    };
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: Default::default(),
    };
    let blocks: Vec<_> = reply
        .iter()
        .flat_map(|bytes| {
            read_packet(
                bytes,
                &PacketConfig {
                    receiver: PacketReceiver::Client,
                    ..probe_config().packet
                },
            )
            .unwrap()
            .bunches
        })
        .filter(|bunch| bunch.header.channel_index == PAWN_CHANNEL_INDEX && !bunch.header.open)
        .flat_map(|bunch| {
            assert!(!bunch.header.partial);
            read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec)
                .unwrap()
                .blocks
        })
        .collect();
    // The stat container's block comes first of the components, then
    // ActorState's.
    let first = blocks
        .iter()
        .position(|block| {
            matches!(
                block.target,
                BlockTarget::SubObject {
                    class: SubObjectClass::StablyNamed,
                    ..
                }
            )
        })
        .unwrap();
    let state_index = if replicate_maxima {
        let stat = &blocks[first];
        assert!(!stat.has_rep_layout);
        let plan = profile
            .pawn_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
            .unwrap()
            .unwrap();
        let mut reader = stat.payload.reader();
        let field =
            read_field_header(&mut reader, plan.content.stat_container_bound, 1 << 20).unwrap();
        let mut field_reader = field.payload.reader();
        read_custom_delta_header(&mut field_reader, engine, 1).unwrap();
        let delta = read_fast_array_delta(
            &mut field_reader,
            &FastArrayItemLayout::Delta(vec![RepCommand::StatPairRepState]),
            &rep_codec,
            FAST_ARRAY_COUNT_CAP,
        )
        .unwrap();
        // MaximumHealth_+ (row 0, the open's item 1): 250 + 50.
        let FastArrayItem::Delta(item) = &delta.changed[0].1 else {
            panic!("delta item");
        };
        assert_eq!(delta.changed[0].0, 1);
        assert_eq!(
            item.entries[0].value,
            RepValue::StatPairRepState(StatPairRepState {
                stat: 0,
                value: 300
            })
        );
        first + 1
    } else {
        // No maximum is projected onto the wire and no speed changed, so
        // the first component is ActorState, with no stat-container delta.
        assert!(blocks[first].has_rep_layout);
        first
    };
    let state = read_rep_properties(
        &mut blocks[state_index].payload.reader(),
        &player_character_state_rep_layout(),
        &rep_codec,
    )
    .unwrap();
    assert!(
        state
            .entries
            .iter()
            .any(|entry| entry.handle == h::MAX_HEALTH && entry.value == RepValue::Int(300))
    );
    for (handle, expected) in [
        (h::HEALTH, 300),
        (h::MAX_STAMINA, 175),
        (h::STAMINA, 175),
        (h::MAX_OXYGEN, 230),
        (h::OXYGEN, 230),
        (h::MAX_WATER, 250),
        (h::WATER, 250),
        (h::MAX_FOOD, 270),
        (h::FOOD, 270),
    ] {
        assert!(
            state
                .entries
                .iter()
                .any(|entry| entry.handle == handle && entry.value == RepValue::Int(expected)),
            "missing bound {handle}: {expected}"
        );
    }
    // TotalExperience from the character profile's XP (41), its debt (-99)
    // not subtracted (F-990).
    assert!(
        state
            .entries
            .iter()
            .any(|entry| entry.handle == h::TOTAL_EXPERIENCE && entry.value == RepValue::Int(41))
    );
}

#[test]
fn returning_pawns_retry_queue_pressure_after_the_other_controllers_friends_list() {
    use icarus_bevy::{
        actor_uids::ActorUidLibrary,
        experimental::{
            actor_channel::BlockTarget,
            packet_lab::DEFAULT_SENT_CAPACITY,
            pawn_open::character_state_handle as h,
            peer_lab::PeerLabAdmission,
            rep_layout::RepValue,
            session_open::{ActorOpenSpec, PathSegment, map_level_chain},
        },
        prospect,
    };
    use scalar::Tag;

    // Full ring refuses the UID; one free record admits the UID but refuses
    // state. A dead saved pawn remains a terminal semantic gap after retry.
    for (free_records, dead) in [(0, false), (1, false), (0, true)] {
        let (mut lab, profile) = uid_lab(ActorUidLibrary::with_random(|| 7));
        let pinned = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let map = PeerLabAdmission::default().map_url;
        lab.enable_player_state_open(profile.player_state_open_plan(map).unwrap().unwrap())
            .unwrap();
        let payload = returning_characters_payload_with_state(
            NET_ID_HEX,
            3,
            &[70_001],
            &[Tag::integer("Health", 60), Tag::boolean("bIsAlive", !dead)],
        );
        lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        lab.enable_returning_characters(
            prospect::saved_player_characters_from_payload(&payload).unwrap(),
        )
        .unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let ((mut first, mut second, first_open), _) = with_server(&mut app, move || {
            // Controller, pawn and PlayerState; no clocks or manager traffic.
            let (mut first, first_open) = join_pinned_open(address, pinned, 3);
            let (second, _) = join_pinned_open(address, pinned, 3);
            exchange_profiles(&mut first, engine, 3, 3);
            (first, second, first_open)
        });
        let fresh_uid = sent_pawn_uid(&profile, &first_open).unwrap();
        assert_eq!(
            app.world()
                .resource::<PeerLab>()
                .stats()
                .players_initialised,
            1
        );
        assert_eq!(
            app.world().resource::<PeerLab>().stats().players_finalised,
            0
        );
        let connection = app.world().resource::<PeerLab>().joined_connections()[0];
        let actor = 42;
        let opened = app.world_mut().resource_mut::<PeerLab>().open_actor(
            connection,
            actor,
            ActorOpenSpec {
                actor: 0,
                archetype: vec![
                    PathSegment::new("Default__Pressure_C", 0x1234_5678, false),
                    PathSegment::new("/Game/Lab/Pressure", 0, false),
                ],
                level: map_level_chain(map).unwrap(),
                location: Some([0.0; 3]),
                rotation: None,
                velocity: None,
                blocks: Vec::new(),
            },
            8,
            engine,
        );
        assert!(opened.is_some());
        // Drain and ACK every prior packet, then consume the resulting ACK.
        // It is the only outstanding server record. Probe collection records
        // headers locally but never sends an ACK on its own.
        let opened = first.collect(Duration::from_millis(250), 32).unwrap();
        assert!(!opened.replies.is_empty());
        first.keepalive().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
        assert_eq!(
            first
                .collect(Duration::from_secs(2), 1)
                .unwrap()
                .replies
                .len(),
            1
        );
        for step in 0..DEFAULT_SENT_CAPACITY - 1 - free_records {
            assert!(
                app.world_mut()
                    .resource_mut::<PeerLab>()
                    .update_actor_movement(
                        connection,
                        actor,
                        [step as f32 + 1.0, 0.0, 0.0],
                        engine,
                    )
            );
            // Drain each UDP datagram without acknowledging it to the server,
            // so socket-buffer capacity cannot turn pressure into packet loss.
            assert_eq!(
                first
                    .collect(Duration::from_secs(2), 1)
                    .unwrap()
                    .replies
                    .len(),
                1
            );
        }
        send_friends_list_updated(&mut second, engine);
        app.world_mut().resource_mut::<PeerLab>().poll();
        let before = app.world().resource::<PeerLab>().stats().clone();
        assert_eq!(before.players_finalised, 1);
        assert_eq!(before.returning_pawns_restored, free_records as u64);
        assert_eq!(before.returning_pawn_updates_sent, 0);
        assert_eq!(before.returning_pawn_errors, u64::from(free_records == 0));
        assert_eq!(before.returning_pawn_update_errors, free_records as u64);
        assert_eq!(before.peers_failed, 0);
        assert_eq!(claimed(&app).contains(&fresh_uid), free_records == 0);
        for _ in 0..8 {
            app.world_mut().resource_mut::<PeerLab>().poll();
        }
        assert_eq!(
            app.world().resource::<PeerLab>().stats(),
            &before,
            "pressure is not retried without notification progress"
        );

        let mut restored_packets = Vec::new();
        if free_records == 1 {
            let queued_uid = first.collect(Duration::from_secs(2), 1).unwrap();
            assert_eq!(queued_uid.replies.len(), 1);
            restored_packets.extend(queued_uid.replies.into_iter().map(|reply| reply.bytes));
        }
        first.keepalive().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
        let expected = 1 + usize::from(!dead) - free_records;
        let repaired = first.collect(Duration::from_secs(2), expected).unwrap();
        assert_eq!(repaired.replies.len(), expected);
        restored_packets.extend(repaired.replies.into_iter().map(|reply| reply.bytes));
        assert_eq!(pawn_uid_update(&profile, &restored_packets), Some(70_001));
        let updates = pawn_property_updates(&profile, &restored_packets);
        assert_eq!(updates.len(), 1 + usize::from(!dead));
        if !dead {
            assert!(updates[1].iter().any(|(target, values)| {
                matches!(target, BlockTarget::SubObject { .. })
                    && values.get(&h::HEALTH) == Some(&RepValue::Int(60))
                    && values.get(&h::TOTAL_EXPERIENCE) == Some(&RepValue::Int(41))
            }));
        }
        let restored = app.world().resource::<PeerLab>().stats();
        assert_eq!(restored.returning_pawns_restored, 1);
        assert_eq!(restored.returning_pawn_updates_sent, u64::from(!dead));
        assert_eq!(restored.returning_pawn_update_gaps, u64::from(dead));
        assert_eq!(restored.returning_pawn_errors, before.returning_pawn_errors);
        assert_eq!(
            restored.returning_pawn_update_errors,
            before.returning_pawn_update_errors
        );
        assert!(!claimed(&app).contains(&fresh_uid));
        assert_eq!(
            claimed(&app).iter().filter(|uid| **uid == 70_001).count(),
            1
        );
        // ACK the restore, then advance notification progress once more.
        // Neither a completed restore nor the dead-save gap may run again.
        for _ in 0..2 {
            first.keepalive().unwrap();
            app.world_mut().resource_mut::<PeerLab>().poll();
            let ack = first.collect(Duration::from_secs(2), 1).unwrap();
            assert_eq!(ack.replies.len(), 1);
            let packets: Vec<_> = ack.replies.into_iter().map(|reply| reply.bytes).collect();
            assert!(pawn_property_updates(&profile, &packets).is_empty());
        }
        let final_stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(final_stats.returning_pawns_restored, 1);
        assert_eq!(final_stats.returning_pawn_updates_sent, u64::from(!dead));
        assert_eq!(final_stats.returning_pawn_update_gaps, u64::from(dead));
        assert_eq!(
            final_stats.returning_pawn_update_errors,
            before.returning_pawn_update_errors
        );
        assert_eq!(final_stats.io_errors, 0);
        first.close().unwrap();
        second.close().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
        assert_eq!(claimed(&app), [70_001]);
    }
}

/// Authored returning modifiers and a real loopback peer. The tracker keeps
/// the exact object/class bindings from the initial restore for later deltas.
struct ModifierTimeFixture {
    app: App,
    client: ProbeClient,
    socket: UdpSocket,
    profile: ReleaseProfile,
    tracker: icarus_bevy::experimental::probe_initialise::ActorChannelTracker,
    targets: std::collections::BTreeMap<i32, icarus_bevy::experimental::actor_channel::BlockTarget>,
    address: SocketAddr,
    connection: u32,
}

type ModifierPeer = (
    ProbeClient,
    UdpSocket,
    icarus_bevy::experimental::probe_initialise::ActorChannelTracker,
    std::collections::BTreeMap<i32, icarus_bevy::experimental::actor_channel::BlockTarget>,
);

impl ModifierTimeFixture {
    fn new() -> Self {
        Self::with_temperature(Default::default())
    }

    fn with_temperature(
        temperature: icarus_bevy::experimental::pawn_open::PawnTemperatureState,
    ) -> Self {
        use icarus_bevy::{
            actor_uids::ActorUidLibrary,
            experimental::{
                modifier_restore::{ModifierRestoreTables, ModifierRow},
                peer_lab::PeerLabAdmission,
                prospect_info::SavedModifierState,
            },
            prospect,
        };
        let mut content = network::pawn_content(None).unwrap();
        content.character_state.extend(temperature.values());
        let (mut lab, profile) = uid_lab_with_content(
            ActorUidLibrary::with_random(|| 7),
            network::peer_lab_config(&enabled(0)),
            content,
        );
        lab.enable_player_state_open(
            profile
                .player_state_open_plan(PeerLabAdmission::default().map_url)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        lab.enable_modifier_restore(ModifierRestoreTables {
            rows: vec![
                ModifierRow {
                    saves: true,
                    ..Default::default()
                };
                2
            ],
            row_index: std::collections::BTreeMap::from([
                ("first".into(), 0),
                ("second".into(), 1),
            ]),
        })
        .unwrap();
        let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &[]);
        lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
        characters[0].modifiers = ["First", "Second"]
            .into_iter()
            .map(|name| SavedModifierState {
                row_name: name.encode_utf16().collect(),
                time_remaining: 100.5,
                initial_lifetime: 300.0,
                duration_buff: 2.0,
                effectiveness: -1,
            })
            .collect();
        lab.enable_returning_characters(characters).unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let (client, socket, tracker, targets) = Self::join(&mut app, address, &profile);
        let connection = app.world().resource::<PeerLab>().joined_connections()[0];
        Self {
            app,
            client,
            socket,
            profile,
            tracker,
            targets,
            address,
            connection,
        }
    }

    fn join(
        app: &mut App,
        address: SocketAddr,
        profile: &ReleaseProfile,
    ) -> (
        ProbeClient,
        UdpSocket,
        icarus_bevy::experimental::probe_initialise::ActorChannelTracker,
        std::collections::BTreeMap<i32, icarus_bevy::experimental::actor_channel::BlockTarget>,
    ) {
        Self::join_servicing(app, address, profile, Vec::new()).0
    }

    fn join_servicing(
        app: &mut App,
        address: SocketAddr,
        profile: &ReleaseProfile,
        others: Vec<ProbeClient>,
    ) -> (ModifierPeer, Vec<ProbeClient>) {
        use icarus_bevy::experimental::{
            probe_initialise::{ActorChannelTracker, initialise_codec},
            rep_layout::RepValue,
        };
        let version = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let ((client, socket, packets, others), _) = with_server(app, move || {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.connect(address).unwrap();
            let mut client =
                ProbeClient::connect(socket.try_clone().unwrap(), probe_config()).unwrap();
            client.hello(version, "").unwrap();
            client.send_control(&[login()], false).unwrap();
            client.collect(Duration::from_secs(3), 1).unwrap();
            client
                .send_control(
                    &[
                        ControlMessage::Netspeed { rate: 100_000 },
                        ControlMessage::Join,
                    ],
                    false,
                )
                .unwrap();
            let mut packets: Vec<_> = client
                .collect(Duration::from_millis(250), 32)
                .unwrap()
                .replies
                .into_iter()
                .map(|reply| reply.bytes)
                .collect();
            let (updates, others) = exchange_profiles_servicing(&mut client, engine, 3, 3, others);
            packets.extend(updates);
            (client, socket, packets, others)
        });
        let mut tracker = ActorChannelTracker::new(
            PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
            initialise_codec(engine).actor,
            client.initial_reliable().0,
        );
        let targets = Self::decode(&mut tracker, engine, &packets)
            .into_iter()
            .map(|(target, values)| {
                let RepValue::Int(uid) = values[&5] else {
                    panic!("modifier UID");
                };
                assert_eq!(values[&8], RepValue::UInt16(503));
                (uid, target)
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(targets.len(), 2);
        ((client, socket, tracker, targets), others)
    }

    fn decode(
        tracker: &mut icarus_bevy::experimental::probe_initialise::ActorChannelTracker,
        engine: u32,
        packets: &[Vec<u8>],
    ) -> Vec<DecodedPawnBlock> {
        use icarus_bevy::experimental::actor_channel::{BlockTarget, SubObjectClass};
        Self::decode_live(tracker, engine, packets)
            .into_iter()
            .flatten()
            .filter(|(target, _)| {
                matches!(
                    target,
                    BlockTarget::SubObject {
                        class: SubObjectClass::Class(_),
                        ..
                    }
                )
            })
            .collect()
    }

    fn decode_live(
        tracker: &mut icarus_bevy::experimental::probe_initialise::ActorChannelTracker,
        engine: u32,
        packets: &[Vec<u8>],
    ) -> Vec<Vec<DecodedPawnBlock>> {
        use icarus_bevy::experimental::{
            actor_channel::{BlockTarget, SubObjectClass, read_actor_bunch_body},
            pawn_open::PAWN_CHANNEL_INDEX,
            probe_initialise::initialise_codec,
            rep_layout::{
                modifier_state_component_rep_layout, player_character_state_rep_layout,
                read_rep_properties,
            },
        };
        let codec = initialise_codec(engine);
        let mut result = Vec::new();
        let mut notes = Vec::new();
        for bytes in packets {
            for bunch in tracker.feed(bytes, &mut notes).unwrap() {
                if bunch.channel_index != PAWN_CHANNEL_INDEX || bunch.open {
                    continue;
                }
                let body = read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor)
                    .unwrap();
                let mut blocks = Vec::new();
                for block in body.blocks {
                    let layout = match &block.target {
                        BlockTarget::SubObject {
                            class: SubObjectClass::Class(_),
                            ..
                        } => modifier_state_component_rep_layout(),
                        BlockTarget::SubObject {
                            object,
                            class: SubObjectClass::StablyNamed,
                        } if tracker.package_map().resolve_path(object.guid)
                            == Some("ActorState") =>
                        {
                            player_character_state_rep_layout()
                        }
                        _ => continue,
                    };
                    assert!(block.has_rep_layout);
                    let mut reader = block.payload.reader();
                    let values = read_rep_properties(&mut reader, &layout, &codec).unwrap();
                    assert!(reader.at_end());
                    blocks.push((
                        block.target,
                        values
                            .entries
                            .into_iter()
                            .map(|entry| (entry.handle, entry.value))
                            .collect(),
                    ));
                }
                if !blocks.is_empty() {
                    result.push(blocks);
                }
            }
        }
        assert!(notes.is_empty(), "{notes:?}");
        result
    }

    fn collect(&mut self) -> Vec<DecodedPawnBlock> {
        use icarus_bevy::experimental::actor_channel::{BlockTarget, SubObjectClass};
        self.collect_live()
            .into_iter()
            .flatten()
            .filter(|(target, _)| {
                matches!(
                    target,
                    BlockTarget::SubObject {
                        class: SubObjectClass::Class(_),
                        ..
                    }
                )
            })
            .collect()
    }

    fn collect_live(&mut self) -> Vec<Vec<DecodedPawnBlock>> {
        let packets: Vec<_> = self
            .client
            .collect(Duration::from_millis(30), 64)
            .unwrap()
            .replies
            .into_iter()
            .map(|reply| reply.bytes)
            .collect();
        Self::decode_live(
            &mut self.tracker,
            self.profile.engine_network_version,
            &packets,
        )
    }

    fn ack(&mut self) -> Vec<DecodedPawnBlock> {
        self.client.keepalive().unwrap();
        self.app.world_mut().resource_mut::<PeerLab>().poll();
        self.collect()
    }

    fn ack_live(&mut self) -> Vec<Vec<DecodedPawnBlock>> {
        self.client.keepalive().unwrap();
        self.app.world_mut().resource_mut::<PeerLab>().poll();
        self.collect_live()
    }

    fn refresh_temperature(
        &mut self,
        patch: icarus_bevy::experimental::pawn_open::PawnTemperatureState,
    ) {
        self.app
            .world_mut()
            .resource_mut::<PeerLab>()
            .refresh_pawn_temperature(self.connection, patch)
            .unwrap();
    }

    fn assert_temperature_block(
        &self,
        block: &DecodedPawnBlock,
        expected: icarus_bevy::experimental::pawn_open::PawnTemperatureState,
    ) {
        use icarus_bevy::experimental::actor_channel::{BlockTarget, SubObjectClass};
        let BlockTarget::SubObject {
            object,
            class: SubObjectClass::StablyNamed,
        } = &block.0
        else {
            panic!("stable ActorState target");
        };
        assert_eq!(
            self.tracker.package_map().resolve_path(object.guid),
            Some("ActorState")
        );
        assert_eq!(block.1, expected.values());
    }

    fn refresh(
        &mut self,
        updates: &[(
            i32,
            icarus_bevy::experimental::modifier_timing::RemainingTime,
        )],
    ) {
        self.app
            .world_mut()
            .resource_mut::<PeerLab>()
            .refresh_restored_modifier_times(self.connection, updates)
            .unwrap();
    }

    fn assert_time_blocks(&self, blocks: &[DecodedPawnBlock], expected: &[(i32, u16)]) {
        use icarus_bevy::experimental::rep_layout::RepValue;
        let expected: Vec<_> = expected
            .iter()
            .map(|(uid, tenths)| {
                (
                    self.targets[uid].clone(),
                    std::collections::BTreeMap::from([(8, RepValue::UInt16(*tenths))]),
                )
            })
            .collect();
        assert_eq!(blocks, expected);
    }
}

#[test]
fn pawn_temperatures_coalesce_with_modifier_times_and_retain_actor_state_identity() {
    use icarus_bevy::experimental::{
        modifier_timing::RemainingTime,
        pawn_open::{PAWN_CHANNEL_INDEX, PawnTemperatureState},
        peer_lab::PeerLabAdmission,
    };
    let mut fixture = ModifierTimeFixture::new();
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(PawnTemperatureState::default())
    );
    let initial = PawnTemperatureState {
        external: Some(-12),
        modified_external: Some(0),
        modified_internal: Some(7),
        internal: Some(37),
    };
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert_eq!(lab.pawn_temperature(u32::MAX), None);
        assert!(lab.refresh_pawn_temperature(u32::MAX, initial).is_err());
        assert_eq!(
            lab.pawn_temperature(fixture.connection),
            Some(PawnTemperatureState::default())
        );
        let plan = fixture
            .profile
            .pawn_open_plan(PeerLabAdmission::default().map_url)
            .unwrap()
            .unwrap();
        assert!(
            lab.enable_pawn_open(
                plan,
                PAWN_CHANNEL_INDEX,
                network::pawn_content(None).unwrap()
            )
            .is_err()
        );
    }
    fixture.refresh_temperature(initial);
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: 2.0,
            replicated_tenths: 20,
        },
    )]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(
        fixture.collect_live().is_empty(),
        "initial restore remains unacknowledged"
    );
    fixture.refresh_temperature(PawnTemperatureState {
        external: Some(-10),
        ..Default::default()
    });
    let mut latest = initial;
    latest.external = Some(-10);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(latest)
    );
    let updates = fixture.ack_live();
    assert_eq!(updates.len(), 1, "both producers share one logical bunch");
    assert_eq!(updates[0].len(), 2);
    fixture.assert_temperature_block(&updates[0][0], latest);
    fixture.assert_time_blocks(&updates[0][1..], &[(1, 20)]);
    let actor_state = updates[0][0].0.clone();
    fixture.refresh_temperature(PawnTemperatureState {
        external: Some(0),
        ..Default::default()
    });
    fixture.refresh(&[(
        2,
        RemainingTime {
            seconds: 3.0,
            replicated_tenths: 30,
        },
    )]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(
        fixture.collect_live().is_empty(),
        "pending live update gates both producers"
    );
    let updates = fixture.ack_live();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].len(), 2);
    assert_eq!(updates[0][0].0, actor_state);
    fixture.assert_temperature_block(
        &updates[0][0],
        PawnTemperatureState {
            external: Some(0),
            ..Default::default()
        },
    );
    fixture.assert_time_blocks(&updates[0][1..], &[(2, 30)]);
    latest.external = Some(0);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(latest)
    );
    assert!(fixture.ack_live().is_empty());
    fixture.refresh_temperature(latest);
    fixture.refresh_temperature(PawnTemperatureState::default());
    for _ in 0..8 {
        fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert!(
        fixture.collect_live().is_empty(),
        "unchanged values and ticks do not publish"
    );
    let stats = fixture.app.world().resource::<PeerLab>().stats();
    assert_eq!(stats.pawn_temperature_updates_queued, 2);
    assert_eq!(stats.modifier_time_updates_queued, 2);
    assert_eq!(stats.pawn_temperature_update_errors, 0);
}

#[test]
fn pawn_temperatures_start_from_only_the_fields_in_the_queued_open() {
    use icarus_bevy::experimental::pawn_open::PawnTemperatureState;
    let initial = PawnTemperatureState {
        external: Some(0),
        internal: Some(36),
        ..Default::default()
    };
    let mut fixture = ModifierTimeFixture::with_temperature(initial);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(initial)
    );
    assert!(fixture.ack_live().is_empty());
    fixture.refresh_temperature(initial);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(
        fixture.collect_live().is_empty(),
        "opening values are already queued"
    );
    let patch = PawnTemperatureState {
        modified_external: Some(0),
        internal: Some(0),
        ..Default::default()
    };
    fixture.refresh_temperature(patch);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    let updates = fixture.collect_live();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].len(), 1);
    fixture.assert_temperature_block(&updates[0][0], patch);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(PawnTemperatureState {
            external: Some(0),
            modified_external: Some(0),
            modified_internal: None,
            internal: Some(0)
        })
    );
    assert!(fixture.ack_live().is_empty());
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .modifier_time_updates_queued,
        0
    );
}

#[test]
fn pawn_temperatures_are_unavailable_when_the_pawn_open_fails() {
    use icarus_bevy::{
        actor_uids::ActorUidLibrary,
        experimental::{pawn_open::PawnTemperatureState, rep_layout::RepValue},
    };
    let mut content = network::pawn_content(None).unwrap();
    content.character_state.insert(8, RepValue::Byte(0));
    let (lab, profile) = uid_lab_with_content(
        ActorUidLibrary::with_random(|| 7),
        network::peer_lab_config(&enabled(0)),
        content,
    );
    let pinned = profile.pin.network_checksum;
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    let address = network::install(&mut app, lab).unwrap();
    let ((client, bytes), _) = with_server(&mut app, move || join_pinned_open(address, pinned, 1));
    assert_eq!(sent_pawn_uid(&profile, &bytes), None);
    let mut lab = app.world_mut().resource_mut::<PeerLab>();
    let connection = lab.joined_connections()[0];
    assert_eq!(lab.stats().pawn_open_errors, 1);
    assert_eq!(lab.pawn_temperature(connection), None);
    assert!(
        lab.refresh_pawn_temperature(
            connection,
            PawnTemperatureState {
                external: Some(0),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(lab.pawn_temperature(connection), None);
    assert_eq!(lab.stats().pawn_temperature_updates_queued, 0);
    with_server(&mut app, move || client.close().unwrap());
}

#[test]
fn pawn_internal_temperature_setter_publishes_handler_state_without_replaying_calls() {
    use icarus_bevy::experimental::{
        pawn_open::PawnTemperatureState, temperature::InternalTemperatureCalls,
    };
    #[derive(Default)]
    struct Calls {
        reads: Vec<(u16, i32)>,
        notifications: Vec<(i32, i32)>,
    }
    impl InternalTemperatureCalls for Calls {
        fn stat(&mut self, state: &mut i32, key: u16) -> i32 {
            self.reads.push((key, *state));
            *state = 91;
            match key {
                0xa2 => 50,
                0xa0 => -10,
                _ => panic!("unexpected stat key"),
            }
        }
        fn temperature_updated(&mut self, state: &mut i32, value: i32) {
            self.notifications.push((*state, value));
            *state = -8;
        }
    }
    let mut fixture = ModifierTimeFixture::with_temperature(PawnTemperatureState {
        internal: Some(37),
        ..Default::default()
    });
    let mut calls = Calls::default();
    assert!(
        fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .set_pawn_internal_temperature(fixture.connection, 100, &mut calls)
            .unwrap()
    );
    assert_eq!(calls.reads, [(0xa2, 37), (0xa0, 91)]);
    assert_eq!(calls.notifications, [(50, 50)]);
    let final_state = PawnTemperatureState {
        internal: Some(-8),
        ..Default::default()
    };
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(final_state)
    );
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(fixture.collect_live().is_empty());
    let updates = fixture.ack_live();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].len(), 1);
    fixture.assert_temperature_block(&updates[0][0], final_state);
    assert!(fixture.ack_live().is_empty());
    assert_eq!(calls.reads.len(), 2);
    assert_eq!(calls.notifications.len(), 1);
    assert!(
        !fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .set_pawn_internal_temperature(fixture.connection, -8, &mut calls)
            .unwrap()
    );
    assert_eq!(
        calls.reads,
        [(0xa2, 37), (0xa0, 91), (0xa2, -8), (0xa0, 91)]
    );
    assert_eq!(calls.notifications, [(50, 50)]);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(final_state),
        "getter mutations are overwritten even when notification is not requested"
    );
    for _ in 0..8 {
        fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert!(fixture.collect_live().is_empty());
    assert_eq!(calls.reads.len(), 4);
    assert_eq!(calls.notifications.len(), 1);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .pawn_temperature_updates_queued,
        1
    );
}

#[test]
fn pawn_internal_temperature_setter_rejects_unknown_state_before_caller_effects() {
    use icarus_bevy::experimental::{
        pawn_open::PawnTemperatureState, temperature::InternalTemperatureCalls,
    };
    struct Uncalled;
    impl InternalTemperatureCalls for Uncalled {
        fn stat(&mut self, _: &mut i32, _: u16) -> i32 {
            panic!("unknown pawn state must not read stats")
        }
        fn temperature_updated(&mut self, _: &mut i32, _: i32) {
            panic!("unknown pawn state must not notify")
        }
    }
    let mut fixture = ModifierTimeFixture::new();
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert!(
            lab.set_pawn_internal_temperature(u32::MAX, 0, &mut Uncalled)
                .is_err()
        );
        assert!(
            lab.set_pawn_internal_temperature(fixture.connection, 0, &mut Uncalled)
                .is_err()
        );
        assert_eq!(
            lab.pawn_temperature(fixture.connection),
            Some(PawnTemperatureState::default())
        );
    }
    assert!(fixture.ack_live().is_empty());
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .pawn_temperature_updates_queued,
        0
    );
}

#[test]
fn restored_modifier_times_retain_raw_bits_and_send_only_explicit_wire_changes() {
    use icarus_bevy::experimental::modifier_timing::RemainingTime;
    let mut fixture = ModifierTimeFixture::new();
    let initial = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .restored_modifier_time(fixture.connection, 1)
        .unwrap();
    assert_eq!(initial.seconds, 50.25);
    assert_eq!(initial.replicated_tenths, 503);
    // The restore is still reliable-pending. Refresh coalesces without
    // publishing ahead of the subobjects whose initial export it depends on.
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: 8.0,
            replicated_tenths: 80,
        },
    )]);
    fixture.refresh(&[
        (
            1,
            RemainingTime {
                seconds: 7.0,
                replicated_tenths: 70,
            },
        ),
        (
            2,
            RemainingTime {
                seconds: 6.0,
                replicated_tenths: 60,
            },
        ),
    ]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(fixture.collect().is_empty());
    let changed = fixture.ack();
    fixture.assert_time_blocks(&changed, &[(1, 70), (2, 60)]);
    // A new desired value waits for the preceding reliable update too.
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: -0.25,
            replicated_tenths: 0,
        },
    )]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(fixture.collect().is_empty());
    let zero = fixture.ack();
    fixture.assert_time_blocks(&zero, &[(1, 0)]);
    assert!(fixture.ack().is_empty());
    let raw_bits = 0x7fc0_1234;
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: f32::from_bits(raw_bits),
            replicated_tenths: 0,
        },
    )]);
    fixture
        .app
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
            100,
        )));
    for _ in 0..8 {
        fixture.app.update();
    }
    assert!(
        fixture.collect().is_empty(),
        "ticks do not infer modifier effects or time updates"
    );
    let raw = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .restored_modifier_time(fixture.connection, 1)
        .unwrap();
    assert_eq!(raw.seconds.to_bits(), raw_bits);
    assert_eq!(raw.replicated_tenths, 0);
    let second = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .restored_modifier_time(fixture.connection, 2)
        .unwrap();
    let next = RemainingTime {
        seconds: f32::INFINITY,
        replicated_tenths: 42,
    };
    for updates in [vec![(1, next), (99, next)], vec![(1, next), (1, next)]] {
        assert!(
            fixture
                .app
                .world_mut()
                .resource_mut::<PeerLab>()
                .refresh_restored_modifier_times(fixture.connection, &updates)
                .is_err()
        );
        assert_eq!(
            fixture
                .app
                .world()
                .resource::<PeerLab>()
                .restored_modifier_time(fixture.connection, 1)
                .unwrap()
                .seconds
                .to_bits(),
            raw_bits
        );
        assert_eq!(
            fixture
                .app
                .world()
                .resource::<PeerLab>()
                .restored_modifier_time(fixture.connection, 2)
                .unwrap(),
            second
        );
    }
    assert!(
        fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .refresh_restored_modifier_times(u32::MAX, &[(1, next)])
            .is_err()
    );
    assert!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(fixture.connection, 99)
            .is_none()
    );
}

#[test]
fn restored_modifier_times_retry_packet_pressure_and_reset_on_reconnect() {
    use icarus_bevy::experimental::{
        modifier_timing::RemainingTime,
        packet_lab::DEFAULT_SENT_CAPACITY,
        pawn_open::PawnTemperatureState,
        peer_lab::PeerLabAdmission,
        session_open::{ActorOpenSpec, PathSegment, map_level_chain},
    };
    let mut fixture = ModifierTimeFixture::new();
    assert!(fixture.ack().is_empty());
    let map = PeerLabAdmission::default().map_url;
    let engine = fixture.profile.engine_network_version;
    assert!(
        fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .open_actor(
                fixture.connection,
                42,
                ActorOpenSpec {
                    actor: 0,
                    archetype: vec![
                        PathSegment::new("Default__ModifierPressure_C", 0x1234_5678, false),
                        PathSegment::new("/Game/Lab/ModifierPressure", 0, false)
                    ],
                    level: map_level_chain(map).unwrap(),
                    location: Some([0.0; 3]),
                    rotation: None,
                    velocity: None,
                    blocks: Vec::new(),
                },
                8,
                engine
            )
            .is_some()
    );
    assert!(fixture.collect().is_empty());
    assert!(fixture.ack().is_empty());
    let mut queued = 0;
    for step in 1..=DEFAULT_SENT_CAPACITY {
        if !fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .update_actor_movement(fixture.connection, 42, [step as f32, 0.0, 0.0], engine)
        {
            break;
        }
        queued += 1;
        assert!(fixture.collect().is_empty());
    }
    assert!(queued > 0 && queued < DEFAULT_SENT_CAPACITY);
    fixture.refresh_temperature(PawnTemperatureState {
        external: Some(4),
        ..Default::default()
    });
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: 4.0,
            replicated_tenths: 40,
        },
    )]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    let errors = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .stats()
        .modifier_time_update_errors;
    assert!(errors > 0);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .pawn_temperature_update_errors,
        errors
    );
    for _ in 0..8 {
        fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .modifier_time_update_errors,
        errors
    );
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: 3.0,
            replicated_tenths: 30,
        },
    )]);
    let patch = PawnTemperatureState {
        external: Some(3),
        ..Default::default()
    };
    fixture.refresh_temperature(patch);
    let changed = fixture.ack_live();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].len(), 2);
    fixture.assert_temperature_block(&changed[0][0], patch);
    fixture.assert_time_blocks(&changed[0][1..], &[(1, 30)]);
    assert!(fixture.ack_live().is_empty());
    let old_connection = fixture.connection;
    fixture.client.close().unwrap();
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(old_connection),
        None
    );
    assert!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(old_connection, 1)
            .is_none()
    );
    let (client, socket, tracker, targets) =
        ModifierTimeFixture::join(&mut fixture.app, fixture.address, &fixture.profile);
    fixture.client = client;
    fixture.socket = socket;
    fixture.tracker = tracker;
    fixture.targets = targets;
    fixture.connection = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .joined_connections()[0];
    assert_ne!(fixture.connection, old_connection);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature(fixture.connection),
        Some(PawnTemperatureState::default())
    );
    assert!(
        fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .refresh_pawn_temperature(old_connection, patch)
            .is_err()
    );
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(fixture.connection, 1)
            .unwrap(),
        RemainingTime {
            seconds: 50.25,
            replicated_tenths: 503
        }
    );
    assert!(
        fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .refresh_restored_modifier_times(
                old_connection,
                &[(
                    1,
                    RemainingTime {
                        seconds: 1.0,
                        replicated_tenths: 10
                    }
                )]
            )
            .is_err()
    );
    assert!(fixture.ack().is_empty());
}

#[test]
fn restored_modifier_time_loss_uses_existing_reliable_retransmission() {
    use icarus_bevy::experimental::{
        modifier_timing::RemainingTime, pawn_open::PawnTemperatureState,
    };
    let mut fixture = ModifierTimeFixture::new();
    assert!(fixture.ack().is_empty());
    let patch = PawnTemperatureState {
        internal: Some(37),
        ..Default::default()
    };
    fixture.refresh_temperature(patch);
    fixture.refresh(&[(
        1,
        RemainingTime {
            seconds: 2.0,
            replicated_tenths: 20,
        },
    )]);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    let queued = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .stats()
        .modifier_time_updates_queued;
    assert!(queued > 0);
    // Read through the cloned socket so the probe never acknowledges this
    // packet. Its next received packet exposes the gap to normal NAK repair.
    fixture
        .socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut discarded = [0; 2048];
    assert!(fixture.socket.recv(&mut discarded).unwrap() > 0);
    assert!(fixture.ack_live().is_empty());
    let resent = fixture.ack_live();
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0].len(), 2);
    fixture.assert_temperature_block(&resent[0][0], patch);
    fixture.assert_time_blocks(&resent[0][1..], &[(1, 20)]);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .pawn_temperature_updates_queued,
        1
    );
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .modifier_time_updates_queued,
        queued,
        "transport repair must not queue another logical update"
    );
    assert!(fixture.ack_live().is_empty());
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .peers_failed,
        0
    );
}

#[test]
fn returning_stat_coverage_preserves_independent_fields_without_guessing_bounds() {
    use icarus_bevy::{
        actor_uids::ActorUidLibrary,
        data_pak::DataTables,
        experimental::{
            actor_channel::{BlockTarget, SubObjectClass, read_actor_bunch_body},
            pawn_open::{PAWN_CHANNEL_INDEX, character_state_handle as h, handle as pawn_handle},
            peer_lab::PeerLabAdmission,
            probe_initialise::{ActorChannelTracker, initialise_codec},
            prospect_info::{SavedActorInventory, SavedItem, SavedModifierState},
            recorders::SavedPlayerState,
            rep_layout::{RepValue, player_character_state_rep_layout, read_rep_properties},
        },
        prospect,
    };
    use scalar::units;

    for (case, gap, stats_sent, health) in [
        ("complete", false, true, Some(350)),
        ("unknown-behaviour", true, false, None),
        ("repeated-row", true, false, None),
        ("invalid-index", true, false, None),
        ("missing-modifier-model", true, false, None),
        ("missing-stat-model", true, false, None),
        ("missing-inventory-model", true, false, None),
        ("inventory-gap", true, false, None),
        ("unmatched-inventory", true, false, None),
        ("unmatched-empty", false, true, Some(350)),
        ("unmatched-item", true, false, None),
        ("missing-inventory-empty", true, false, None),
        ("empty-inventory", false, false, None),
        ("opening-items", false, true, Some(300)),
        ("opening-items-without-stats", true, false, None),
        ("opening-weight", false, true, Some(175)),
        ("opening-weight-without-stats", true, false, None),
        ("negative", false, true, Some(300)),
        ("unsaved", false, true, Some(300)),
        ("invalid-name", false, true, Some(300)),
        ("missing-model-negative", false, true, Some(300)),
        ("missing-model-nan", false, true, Some(300)),
        ("unchanged-without-models", false, false, None),
    ] {
        let mut tables = restored_stat_fixture_tables();
        let modifier_table = tables
            .iter_mut()
            .find(|(name, _)| *name == "Modifiers/D_ModifierStates.json")
            .unwrap();
        modifier_table.1 = serde_json::to_vec(&serde_json::json!({"Rows": [
            {"Name": "Overburdened", "GrantedStats": {"(Value=\"BaseMaximumHealth_+\")": -75}},
            {"Name": "Boost", "GrantedStats": {"(Value=\"BaseMaximumHealth_+\")": 100}},
            {"Name": "Unknown", "Behaviour": "/Game/Authored/Unknown.Unknown_C", "GrantedStats": {"(Value=\"BaseMaximumHealth_+\")": 200}},
            {"Name": "Unsaved", "SaveToDatabase": false, "GrantedStats": {"(Value=\"BaseMaximumHealth_+\")": 500}}
        ]})).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let pak = directory.path().join("data.pak");
        fs::write(&pak, pak_writer::official_pak(&tables)).unwrap();
        let gameplay = pak_writer::authored_gameplay(&pak);
        let mut tables = DataTables::runtime(&pak, &gameplay).unwrap();
        let mut content = network::pawn_content(Some(&mut tables)).unwrap();
        if matches!(case, "opening-weight" | "opening-weight-without-stats") {
            content.inventories[0].current_weight = Some(100_001);
        }
        if matches!(case, "opening-items" | "opening-items-without-stats") {
            let equipment = content
                .inventories
                .iter_mut()
                .find(|inventory| inventory.info_row == 2)
                .unwrap();
            equipment.slots.items[0].item = Some(icarus_bevy::experimental::pawn_open::SlotItem {
                dynamic: vec![(7, 1)],
                ..icarus_bevy::experimental::pawn_open::SlotItem::new(0).unwrap()
            });
            equipment.slots.replication_key += 1;
            equipment.current_weight = Some(500);
        }
        let inventories = content.inventories.clone();
        let profile = ReleaseProfile::load(&release_toml()).unwrap();
        let pinned = profile.pin.network_checksum;
        let engine = profile.engine_network_version;
        let map = PeerLabAdmission::default().map_url;
        let pawn = profile.pawn_open_plan(map).unwrap().unwrap();
        let mut lab = PeerLab::bind(
            0,
            network::peer_lab_config(&enabled(0)).with_release_profile(&profile),
        )
        .unwrap();
        lab.enable_player_controller_open(
            profile
                .player_controller_open_plan(map, network::SPAWN_LOCATION)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        lab.enable_player_state_open(profile.player_state_open_plan(map).unwrap().unwrap())
            .unwrap();
        lab.enable_pawn_open(pawn.clone(), PAWN_CHANNEL_INDEX, content)
            .unwrap();
        lab.enable_actor_uids(ActorUidLibrary::with_random(|| 7))
            .unwrap();
        lab.enable_pawn_restore_item_rows(tables.rows(network::ITEMS_STATIC_TABLE).unwrap())
            .unwrap();
        if !matches!(
            case,
            "missing-inventory-model" | "missing-inventory-empty" | "unchanged-without-models"
        ) {
            lab.enable_inventory_restore(
                network::inventory_restore_tables(&mut tables, &inventories).unwrap(),
            )
            .unwrap();
        }
        if !matches!(
            case,
            "missing-modifier-model"
                | "missing-model-negative"
                | "missing-model-nan"
                | "unchanged-without-models"
        ) {
            let mut modifiers = network::modifier_restore_tables(&mut tables).unwrap();
            if case == "invalid-index" {
                modifiers.row_index.insert("boost".into(), u16::MAX);
            }
            lab.enable_modifier_restore(modifiers).unwrap();
        }
        if !matches!(
            case,
            "missing-stat-model"
                | "opening-items-without-stats"
                | "opening-weight-without-stats"
                | "unchanged-without-models"
        ) {
            lab.enable_stat_restore(network::stat_restore_tables(&mut tables).unwrap())
                .unwrap();
        }
        lab.set_linked_inventories(std::collections::BTreeMap::new())
            .unwrap();
        let payload = returning_characters_payload_with_state(NET_ID_HEX, 3, &[70_001], &[]);
        lab.seed_actor_uids(prospect::saved_actor_uids_from_payload(&payload).unwrap())
            .unwrap();
        let mut characters = prospect::saved_player_characters_from_payload(&payload).unwrap();
        characters[0].state = SavedPlayerState {
            health: Some(350),
            oxygen_level: Some(17),
            food_level: Some(19),
            water_level: Some(23),
            radiation_level: Some(29),
            respawn_count: Some(3),
            has_granted_loadout: Some(true),
            ..Default::default()
        };
        if !matches!(
            case,
            "unchanged-without-models" | "opening-weight" | "opening-weight-without-stats"
        ) {
            characters[0].inventories = vec![SavedActorInventory {
                id: 2,
                items: vec![SavedItem {
                    location: 0,
                    row_name: units("Helmet"),
                    dynamic: vec![(7, 1)],
                    owner_lookup_id: -1,
                    living_slots: usize::from(case == "inventory-gap"),
                    ..Default::default()
                }],
            }];
            // The pawn opens Hands and Equipment. ID 0 exists only in the table.
            if matches!(case, "unmatched-inventory" | "unmatched-empty") {
                let mut extra = characters[0].inventories[0].clone();
                extra.id = 0;
                if case == "unmatched-empty" {
                    extra.items.clear();
                }
                characters[0].inventories.push(extra);
            } else if case == "unmatched-item" {
                characters[0].inventories[0].items.push(SavedItem {
                    row_name: units("Missing"),
                    ..Default::default()
                });
            }
            let modifier = |name: &str, remaining| SavedModifierState {
                row_name: units(name),
                time_remaining: remaining,
                initial_lifetime: 300.0,
                duration_buff: 1.0,
                effectiveness: -1,
            };
            if matches!(
                case,
                "missing-inventory-empty"
                    | "empty-inventory"
                    | "opening-items"
                    | "opening-items-without-stats"
            ) {
                characters[0].inventories[0].items.clear();
            }
            characters[0].modifiers = match case {
                "missing-inventory-empty"
                | "empty-inventory"
                | "opening-items"
                | "opening-items-without-stats" => Vec::new(),
                "unknown-behaviour" => vec![modifier("Boost", 100.0), modifier("Unknown", 100.0)],
                "repeated-row" => vec![modifier("Boost", 100.0), modifier("Boost", 100.0)],
                "negative" | "missing-model-negative" => vec![modifier("Boost", -1.0)],
                "missing-model-nan" => vec![modifier("Boost", f32::NAN)],
                "unsaved" => vec![modifier("Unsaved", 100.0)],
                "invalid-name" => vec![modifier("Absent", 100.0)],
                _ => vec![modifier("Boost", 100.0)],
            };
        }
        lab.enable_returning_characters(characters).unwrap();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        let address = network::install(&mut app, lab).unwrap();
        let ((mut client, packets), _) = with_server(&mut app, move || {
            let (mut client, mut packets) = join_pinned_open(address, pinned, 32);
            packets.extend(exchange_profiles(&mut client, engine, 3, 3));
            (client, packets)
        });
        let stats = app.world().resource::<PeerLab>().stats();
        assert_eq!(stats.returning_pawn_updates_sent, 1, "{case}");
        if case.starts_with("unmatched-") {
            assert_eq!(stats.returning_inventory_gaps, u64::from(gap), "{case}");
            assert_eq!(stats.returning_inventories_sent, u64::from(!gap), "{case}");
            assert_eq!(stats.returning_modifiers_sent, 1, "{case}");
        }
        assert_eq!(stats.returning_stat_gaps, u64::from(gap), "{case}");
        assert_eq!(stats.returning_stats_sent, u64::from(stats_sent), "{case}");
        assert_eq!(stats.returning_pawn_update_errors, 0, "{case}");
        let codec = initialise_codec(engine);
        let mut tracker = ActorChannelTracker::new(
            PacketConfig {
                receiver: PacketReceiver::Client,
                ..probe_config().packet
            },
            codec.actor,
            client.initial_reliable().0,
        );
        let mut state = std::collections::BTreeMap::new();
        let mut actor = std::collections::BTreeMap::new();
        let mut stat_blocks = 0;
        let mut notes = Vec::new();
        let state_layout = player_character_state_rep_layout();
        for packet in &packets {
            for bunch in tracker.feed(packet, &mut notes).unwrap() {
                if bunch.channel_index != PAWN_CHANNEL_INDEX || bunch.open {
                    continue;
                }
                for block in read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor)
                    .unwrap()
                    .blocks
                {
                    let destination = match block.target {
                        BlockTarget::Actor => Some((&mut actor, &pawn.layout)),
                        BlockTarget::SubObject {
                            class: SubObjectClass::StablyNamed,
                            ..
                        } if block.has_rep_layout => Some((&mut state, &state_layout)),
                        BlockTarget::SubObject {
                            class: SubObjectClass::StablyNamed,
                            ..
                        } => {
                            stat_blocks += 1;
                            None
                        }
                        _ => None,
                    };
                    if let Some((output, layout)) = destination {
                        output.extend(
                            read_rep_properties(&mut block.payload.reader(), layout, &codec)
                                .unwrap()
                                .entries
                                .into_iter()
                                .map(|entry| (entry.handle, entry.value)),
                        );
                    }
                }
            }
        }
        assert!(notes.is_empty(), "{case}: {notes:?}");
        assert_eq!(stat_blocks, usize::from(stats_sent), "{case}");
        assert_eq!(
            state.get(&h::HEALTH),
            health.map(RepValue::Int).as_ref(),
            "{case}"
        );
        for handle in [
            h::OXYGEN,
            h::FOOD,
            h::WATER,
            h::MAX_HEALTH,
            h::MAX_OXYGEN,
            h::MAX_FOOD,
            h::MAX_WATER,
            h::STAMINA,
            h::MAX_STAMINA,
            h::CURRENT_ALIVE_STATE,
        ] {
            if gap {
                assert!(
                    !state.contains_key(&handle),
                    "{case}: unexpected handle {handle}"
                );
            }
        }
        assert_eq!(state.get(&h::RADIATION), Some(&RepValue::Int(29)), "{case}");
        assert_eq!(
            state.get(&h::TOTAL_EXPERIENCE),
            Some(&RepValue::Int(41)),
            "{case}"
        );
        assert_eq!(
            actor.get(
                &pawn
                    .layout_version
                    .wire_handle(pawn_handle::RESPAWN_COUNT)
                    .unwrap()
            ),
            Some(&RepValue::Int(3)),
            "{case}"
        );
        assert_eq!(
            actor.get(
                &pawn
                    .layout_version
                    .wire_handle(pawn_handle::HAS_GRANTED_LOADOUT)
                    .unwrap()
            ),
            Some(&RepValue::Bool(true)),
            "{case}"
        );
        // A later ACK must not repeat the restore or turn an unknown input into
        // an inferred baseline. The original record remains the retained input.
        client.keepalive().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
        assert_eq!(
            app.world()
                .resource::<PeerLab>()
                .stats()
                .returning_pawn_updates_sent,
            1,
            "{case}"
        );
        client.close().unwrap();
        app.world_mut().resource_mut::<PeerLab>().poll();
    }
}

#[test]
fn native_modifier_setter_notifies_once_and_publishes_handler_resolved_time() {
    use icarus_bevy::experimental::modifier_timing::{RemainingTime, RemainingTimeChange};
    use std::cell::Cell;

    let mut fixture = ModifierTimeFixture::new();
    assert!(fixture.ack().is_empty());
    let notified = Cell::new(0);
    let raw_only = fixture
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .set_restored_modifier_time(fixture.connection, 1, 50.26, |state| {
            notified.set(notified.get() + 1);
            assert_eq!(
                *state,
                RemainingTime {
                    seconds: 50.26,
                    replicated_tenths: 503
                }
            );
        })
        .unwrap();
    assert_eq!(
        raw_only,
        RemainingTimeChange {
            call_on_rep: true,
            wire_changed: false
        }
    );
    assert_eq!(notified.get(), 1);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(fixture.connection, 1)
            .unwrap()
            .seconds,
        50.26
    );
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(
        fixture.collect().is_empty(),
        "accepted raw-only changes notify without sending"
    );
    assert_eq!(notified.get(), 1);

    let overflow = fixture
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .set_restored_modifier_time(fixture.connection, 1, f32::MAX, |state| {
            notified.set(notified.get() + 1);
            assert_eq!(
                *state,
                RemainingTime {
                    seconds: f32::MAX,
                    replicated_tenths: 503
                }
            );
        })
        .unwrap();
    assert_eq!(overflow, raw_only);
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(fixture.connection, 1)
            .unwrap()
            .seconds,
        f32::MAX
    );
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(fixture.collect().is_empty());
    assert_eq!(notified.get(), 2);

    // The setter would change the wire to 124; the caller's notification
    // instead restores its previous wire field and overrides raw seconds.
    let overridden = fixture
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .set_restored_modifier_time(fixture.connection, 1, 12.34, |state| {
            notified.set(notified.get() + 1);
            assert_eq!(
                *state,
                RemainingTime {
                    seconds: 12.34,
                    replicated_tenths: 124
                }
            );
            *state = RemainingTime {
                seconds: 60.0,
                replicated_tenths: 503,
            };
        })
        .unwrap();
    assert_eq!(
        overridden,
        RemainingTimeChange {
            call_on_rep: true,
            wire_changed: true
        }
    );
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(
        fixture.collect().is_empty(),
        "publish the handler's final wire value"
    );
    assert_eq!(notified.get(), 3);

    // Conversely, a raw-only setter can notify a handler that changes the
    // wire field. Its own return value still describes the pre-handler write.
    let final_bits = 0x7fc0_5678;
    let changed = fixture
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .set_restored_modifier_time(fixture.connection, 1, 50.27, |state| {
            notified.set(notified.get() + 1);
            assert_eq!(
                *state,
                RemainingTime {
                    seconds: 50.27,
                    replicated_tenths: 503
                }
            );
            *state = RemainingTime {
                seconds: f32::from_bits(final_bits),
                replicated_tenths: 17,
            };
        })
        .unwrap();
    assert_eq!(changed, raw_only);
    let retained = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .restored_modifier_time(fixture.connection, 1)
        .unwrap();
    assert_eq!(retained.seconds.to_bits(), final_bits);
    assert_eq!(retained.replicated_tenths, 17);
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    let packets = fixture.collect();
    fixture.assert_time_blocks(&packets, &[(1, 17)]);
    assert_eq!(notified.get(), 4);
    assert!(fixture.ack().is_empty());
    for _ in 0..3 {
        fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert!(fixture.collect().is_empty());
    assert_eq!(
        notified.get(),
        4,
        "ACKs and polling never replay caller effects"
    );
}

#[test]
fn native_modifier_setter_rejections_leave_time_and_notification_untouched() {
    use icarus_bevy::experimental::modifier_timing::{RemainingTime, RemainingTimeChange};

    let mut fixture = ModifierTimeFixture::new();
    assert!(fixture.ack().is_empty());
    let initial = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .restored_modifier_time(fixture.connection, 1)
        .unwrap();
    for requested in [initial.seconds, f32::NAN] {
        let change = fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .set_restored_modifier_time(fixture.connection, 1, requested, |_| {
                panic!("rejected setter must not notify")
            })
            .unwrap();
        assert_eq!(change, RemainingTimeChange::default());
        assert_eq!(
            fixture
                .app
                .world()
                .resource::<PeerLab>()
                .restored_modifier_time(fixture.connection, 1)
                .unwrap(),
            initial
        );
    }
    for (connection, uid) in [(u32::MAX, 1), (fixture.connection, 99)] {
        assert!(
            fixture
                .app
                .world_mut()
                .resource_mut::<PeerLab>()
                .set_restored_modifier_time(connection, uid, 1.0, |_| panic!(
                    "unknown identity must not notify"
                ))
                .is_err()
        );
        assert_eq!(
            fixture
                .app
                .world()
                .resource::<PeerLab>()
                .restored_modifier_time(fixture.connection, 1)
                .unwrap(),
            initial
        );
    }
    // The resolved-state API remains independent. Preserve its wire value
    // while admitting special raw values to exercise setter comparisons.
    for (bits, requested) in [
        (0.0_f32.to_bits(), -0.0),
        ((-0.0_f32).to_bits(), 0.0),
        (0x7fc0_1234, 1.0),
    ] {
        fixture.refresh(&[(
            1,
            RemainingTime {
                seconds: f32::from_bits(bits),
                replicated_tenths: initial.replicated_tenths,
            },
        )]);
        let change = fixture
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .set_restored_modifier_time(fixture.connection, 1, requested, |_| {
                panic!("equal or unordered input must not notify")
            })
            .unwrap();
        assert_eq!(change, RemainingTimeChange::default());
        let retained = fixture
            .app
            .world()
            .resource::<PeerLab>()
            .restored_modifier_time(fixture.connection, 1)
            .unwrap();
        assert_eq!(retained.seconds.to_bits(), bits);
        assert_eq!(retained.replicated_tenths, initial.replicated_tenths);
    }
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    assert!(fixture.collect().is_empty());
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .stats()
            .modifier_time_updates_queued,
        0
    );
}

#[derive(Default)]
struct AuthoredTemperatureTickCalls {
    reads: Vec<(u16, i32)>,
    requests: Vec<i32>,
}

impl icarus_bevy::experimental::temperature::TemperatureTickCalls for AuthoredTemperatureTickCalls {
    fn stat(
        &mut self,
        state: &mut icarus_bevy::experimental::temperature::TemperatureTickState,
        key: u16,
    ) -> i32 {
        self.reads.push((key, state.internal));
        match key {
            0x9d => 1,
            0xa8 | 0xaa => 100,
            _ => panic!("unexpected stat read"),
        }
    }
    fn cache_temperature_singleton(
        &mut self,
        _: &mut icarus_bevy::experimental::temperature::TemperatureTickState,
    ) {
        panic!("authored context already has its singleton")
    }
    fn environmental_temperature(
        &mut self,
        _: &mut icarus_bevy::experimental::temperature::TemperatureTickState,
    ) -> i32 {
        panic!("authored sample interval has not elapsed")
    }
    fn external_temperature_updated(
        &mut self,
        _: &mut icarus_bevy::experimental::temperature::TemperatureTickState,
        _: i32,
    ) {
        panic!("no environmental sample")
    }
    fn set_internal_temperature(
        &mut self,
        state: &mut icarus_bevy::experimental::temperature::TemperatureTickState,
        requested: i32,
    ) {
        self.requests.push(requested);
        state.internal = requested;
    }
}

fn authored_temperature_tick_context()
-> icarus_bevy::experimental::peer_lab::PawnTemperatureTickContext {
    icarus_bevy::experimental::peer_lab::PawnTemperatureTickContext {
        required_reference_present: true,
        singleton_cached: true,
        sample_interval_seconds: 100.0,
        sample_elapsed_seconds: 0.0,
        internal_remainder: 0.25,
    }
}

fn authored_tick_temperatures() -> icarus_bevy::experimental::pawn_open::PawnTemperatureState {
    icarus_bevy::experimental::pawn_open::PawnTemperatureState {
        external: Some(0),
        modified_external: Some(0),
        modified_internal: Some(100),
        internal: Some(0),
    }
}

#[test]
fn pawn_temperature_tick_requires_known_connection_complete_values_and_configuration() {
    use icarus_bevy::experimental::pawn_open::PawnTemperatureState;
    let mut fixture = ModifierTimeFixture::new();
    let context = authored_temperature_tick_context();
    let mut calls = AuthoredTemperatureTickCalls::default();
    let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
    assert!(
        lab.configure_pawn_temperature_tick(u32::MAX, context)
            .is_err()
    );
    assert!(
        lab.tick_pawn_temperature(u32::MAX, 1.0, &mut calls)
            .is_err()
    );
    // Progressively supplying fields still rejects until all four are known.
    for patch in [
        PawnTemperatureState::default(),
        PawnTemperatureState {
            external: Some(0),
            ..Default::default()
        },
        PawnTemperatureState {
            modified_external: Some(0),
            ..Default::default()
        },
        PawnTemperatureState {
            modified_internal: Some(100),
            ..Default::default()
        },
    ] {
        lab.refresh_pawn_temperature(fixture.connection, patch)
            .unwrap();
        assert!(
            lab.configure_pawn_temperature_tick(fixture.connection, context)
                .is_err()
        );
        assert!(
            lab.tick_pawn_temperature(fixture.connection, 1.0, &mut calls)
                .is_err()
        );
        assert_eq!(lab.pawn_temperature_tick_context(fixture.connection), None);
    }
    lab.refresh_pawn_temperature(fixture.connection, authored_tick_temperatures())
        .unwrap();
    assert!(
        lab.tick_pawn_temperature(fixture.connection, 1.0, &mut calls)
            .is_err()
    );
    assert!(calls.reads.is_empty());
    assert!(calls.requests.is_empty());
    lab.configure_pawn_temperature_tick(fixture.connection, context)
        .unwrap();
    assert_eq!(
        lab.pawn_temperature_tick_context(fixture.connection),
        Some(context)
    );
    assert_eq!(
        lab.pawn_temperature(fixture.connection),
        Some(authored_tick_temperatures())
    );
}

#[test]
fn pawn_temperature_ticks_retain_fractional_progress_and_publish_latest_values_after_ack() {
    use icarus_bevy::experimental::{
        pawn_open::PawnTemperatureState, temperature::InternalTemperatureCalls,
    };
    struct Bounds;
    impl InternalTemperatureCalls for Bounds {
        fn stat(&mut self, _: &mut i32, key: u16) -> i32 {
            match key {
                0xa2 => 1000,
                0xa0 => -1000,
                _ => panic!("unexpected bound"),
            }
        }
        fn temperature_updated(&mut self, _: &mut i32, _: i32) {}
    }
    let mut fixture = ModifierTimeFixture::with_temperature(authored_tick_temperatures());
    let mut calls = AuthoredTemperatureTickCalls::default();
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        lab.configure_pawn_temperature_tick(
            fixture.connection,
            authored_temperature_tick_context(),
        )
        .unwrap();
        lab.tick_pawn_temperature(fixture.connection, 0.5, &mut calls)
            .unwrap();
        lab.tick_pawn_temperature(fixture.connection, 0.25, &mut calls)
            .unwrap();
        assert_eq!(
            lab.pawn_temperature(fixture.connection).unwrap().internal,
            Some(62)
        );
        let context = lab
            .pawn_temperature_tick_context(fixture.connection)
            .unwrap();
        assert_eq!(
            (context.sample_elapsed_seconds, context.internal_remainder),
            (0.75, 0.75)
        );
        lab.poll();
    }
    assert!(
        fixture.collect_live().is_empty(),
        "restore is still awaiting ACK"
    );
    fixture.refresh_temperature(PawnTemperatureState {
        modified_internal: Some(70),
        ..Default::default()
    });
    let context = {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert!(
            lab.set_pawn_internal_temperature(fixture.connection, 69, &mut Bounds)
                .unwrap()
        );
        lab.tick_pawn_temperature(fixture.connection, 0.5, &mut calls)
            .unwrap();
        assert_eq!(
            lab.pawn_temperature(fixture.connection).unwrap().internal,
            Some(70)
        );
        lab.pawn_temperature_tick_context(fixture.connection)
            .unwrap()
    };
    assert_eq!(
        (context.sample_elapsed_seconds, context.internal_remainder),
        (1.25, 0.25)
    );
    assert_eq!(
        calls.reads,
        [
            (0x9d, 0),
            (0xaa, 0),
            (0x9d, 50),
            (0xaa, 50),
            (0x9d, 69),
            (0xaa, 69)
        ]
    );
    assert_eq!(calls.requests, [50, 62, 70]);
    let updates = fixture.ack_live();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].len(), 1);
    fixture.assert_temperature_block(
        &updates[0][0],
        PawnTemperatureState {
            modified_internal: Some(70),
            internal: Some(70),
            ..Default::default()
        },
    );
    assert!(fixture.ack_live().is_empty());
    for _ in 0..4 {
        fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    }
    assert_eq!(
        fixture
            .app
            .world()
            .resource::<PeerLab>()
            .pawn_temperature_tick_context(fixture.connection),
        Some(context)
    );
    assert_eq!(calls.reads.len(), 6);
    assert_eq!(calls.requests, [50, 62, 70]);
    assert!(fixture.collect_live().is_empty());
}

#[test]
fn pawn_temperature_tick_contexts_are_per_connection_and_discarded_on_close() {
    let mut fixture = ModifierTimeFixture::with_temperature(authored_tick_temperatures());
    let address = fixture.address;
    let version = fixture.profile.pin.network_checksum;
    let ((second, _), _) = with_server(&mut fixture.app, move || {
        join_pinned_open(address, version, 3)
    });
    let second_connection = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .joined_connections()
        .into_iter()
        .find(|id| *id != fixture.connection)
        .unwrap();
    let context = authored_temperature_tick_context();
    let mut calls = AuthoredTemperatureTickCalls::default();
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert_eq!(
            lab.pawn_temperature(second_connection),
            Some(authored_tick_temperatures())
        );
        lab.configure_pawn_temperature_tick(fixture.connection, context)
            .unwrap();
        lab.configure_pawn_temperature_tick(second_connection, context)
            .unwrap();
        lab.tick_pawn_temperature(fixture.connection, 0.5, &mut calls)
            .unwrap();
        assert_eq!(
            lab.pawn_temperature_tick_context(second_connection),
            Some(context)
        );
        assert_eq!(
            lab.pawn_temperature(second_connection),
            Some(authored_tick_temperatures())
        );
        lab.tick_pawn_temperature(second_connection, 0.25, &mut calls)
            .unwrap();
        assert_eq!(
            lab.pawn_temperature(second_connection).unwrap().internal,
            Some(25)
        );
        assert_eq!(
            lab.pawn_temperature(fixture.connection).unwrap().internal,
            Some(50)
        );
        assert_eq!(
            lab.pawn_temperature_tick_context(fixture.connection)
                .unwrap()
                .sample_elapsed_seconds,
            0.5
        );
        assert_eq!(
            lab.pawn_temperature_tick_context(second_connection)
                .unwrap()
                .sample_elapsed_seconds,
            0.25
        );
    }
    second.close().unwrap();
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert_eq!(lab.pawn_temperature_tick_context(second_connection), None);
        assert!(
            lab.tick_pawn_temperature(second_connection, 1.0, &mut calls)
                .is_err()
        );
        assert_eq!(
            lab.pawn_temperature(fixture.connection).unwrap().internal,
            Some(50)
        );
    }
    let ((third, _), _) = with_server(&mut fixture.app, move || {
        join_pinned_open(address, version, 3)
    });
    let third_connection = fixture
        .app
        .world()
        .resource::<PeerLab>()
        .joined_connections()
        .into_iter()
        .find(|id| *id != fixture.connection)
        .unwrap();
    assert_ne!(third_connection, second_connection);
    {
        let mut lab = fixture.app.world_mut().resource_mut::<PeerLab>();
        assert_eq!(lab.pawn_temperature_tick_context(third_connection), None);
        assert_eq!(
            lab.pawn_temperature(third_connection),
            Some(authored_tick_temperatures())
        );
        assert!(
            lab.tick_pawn_temperature(third_connection, 1.0, &mut calls)
                .is_err()
        );
    }
    assert_eq!(calls.requests, [50, 25]);
    third.close().unwrap();
    fixture.app.world_mut().resource_mut::<PeerLab>().poll();
}

#[test]
fn configured_controller_startup_is_explicit_ordered_and_bounded() {
    use icarus_bevy::experimental::peer_lab::ControllerStartupAction::{
        FlushLevelStreaming, RestartPawn,
    };
    assert!(NetworkConfig::default().controller_startup.is_empty());
    let parsed: ServerConfig = toml::from_str(
        "[network]\ncontroller_startup = ['restart-pawn', 'flush-level-streaming']\n",
    )
    .unwrap();
    assert_eq!(
        parsed.network.controller_startup,
        vec![RestartPawn, FlushLevelStreaming]
    );
    assert!(parsed.validate().is_ok());
    let encoded = toml::to_string(&ServerConfig::default()).unwrap();
    assert!(!encoded.contains("controller_startup"));
    assert!(
        toml::from_str::<ServerConfig>("[network]\ncontroller_startup = ['unknown']\n").is_err()
    );
    let excessive = NetworkConfig {
        controller_startup: vec![FlushLevelStreaming; 33],
        ..NetworkConfig::default()
    };
    assert!(excessive.validate().is_err());
}

#[test]
fn startup_without_release_rejects_before_occupied_bind() {
    use icarus_bevy::experimental::peer_lab::ControllerStartupAction::FlushLevelStreaming;
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut config = enabled(occupied.local_addr().unwrap().port());
    config.controller_startup = vec![FlushLevelStreaming];
    let error = network::bind(&config)
        .err()
        .expect("startup requires release");
    let message = format!("{error:#}");
    assert!(
        message.contains("controller startup requires a release profile"),
        "{message}"
    );
    assert!(!message.contains("bind the experimental"), "{message}");
}

#[test]
fn startup_config_cli_override_preserves_order_without_creating_state() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let config = directory.path().join("server.toml");
    fs::write(
        &config,
        "[network]\ncontroller_startup = ['flush-level-streaming']\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["check-config", "--config"])
        .arg(&config)
        .arg("--data-dir")
        .arg(&state)
        .args([
            "--controller-startup",
            "restart-pawn",
            "--controller-startup",
            "flush-level-streaming",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: ServerConfig =
        toml::from_str(std::str::from_utf8(&output.stdout).unwrap()).unwrap();
    use icarus_bevy::experimental::peer_lab::ControllerStartupAction::{
        FlushLevelStreaming, RestartPawn,
    };
    assert_eq!(
        parsed.network.controller_startup,
        vec![RestartPawn, FlushLevelStreaming]
    );
    assert!(!state.exists());
}

#[test]
fn startup_missing_release_fails_before_socket_and_state_creation() {
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let config = directory.path().join("server.toml");
    fs::write(
        &config,
        format!(
            "[network]\nenabled = true\nport = {}\ncontroller_startup = ['restart-pawn']\n",
            occupied.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["run", "--config"])
        .arg(config)
        .arg("--data-dir")
        .arg(&state)
        .args(["--max-ticks", "1"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("controller startup requires a release profile"),
        "{stderr}"
    );
    assert!(!stderr.contains("bind the experimental"), "{stderr}");
    assert!(!stderr.contains("\"event\":\"started\""), "{stderr}");
    assert!(!state.exists());
}

#[test]
fn disabled_network_ignores_startup_without_loading_release_or_binding() {
    use icarus_bevy::experimental::peer_lab::ControllerStartupAction::RestartPawn;
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let config = NetworkConfig {
        enabled: false,
        port: occupied.local_addr().unwrap().port(),
        release_profile: Some(std::path::PathBuf::from("missing-startup-release.toml")),
        controller_startup: vec![RestartPawn],
        ..NetworkConfig::default()
    };
    assert!(network::bind(&config).unwrap().is_none());
}

#[test]
fn startup_validator_rejects_restart_without_pawn() {
    use icarus_bevy::experimental::peer_lab::{
        ControllerStartupAction::RestartPawn, PeerLabAdmission, validate_controller_startup,
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let controller = profile
        .player_controller_open_plan(PeerLabAdmission::default().map_url, network::SPAWN_LOCATION)
        .unwrap()
        .unwrap();
    let error = validate_controller_startup(&profile, &[RestartPawn], &controller, false)
        .expect_err("restart without pawn");
    assert!(format!("{error:#}").contains("restart requires a pawn plan"));
}

#[test]
fn controller_startup_production_reports_periodic_and_pre_shutdown_readiness() {
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("controller_startup = ['flush-level-streaming', 'restart-pawn']\n");
    text.push_str(
        "pawn_move_acks = true\nauthoritative_movement = true\nrefused_walk_correction = true\n",
    );
    fs::write(&config, text).unwrap();
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, listening) = listening_address(&mut server);
    assert_eq!(listening["refused_walk_correction"], true);
    assert_eq!(
        listening["controller_startup"],
        serde_json::json!(["flush-level-streaming", "restart-pawn"])
    );
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let (mut client, _) = join_pinned_open(address, profile.pin.network_checksum, 32);
    // Drain and acknowledge authored traffic until a periodic receipt confirms
    // settlement; queue admission alone does not establish transport delivery.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        client.collect(Duration::from_millis(250), 32).unwrap();
        client.keepalive().unwrap();
        let status = server.event("status");
        if status["readiness"]["controller_startup_actions_queued"] == 2
            && status["readiness"]["initial_open_outcomes"]["sequences_settled"] == 1
        {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "initial opens did not settle: {status}"
        );
    };
    let initial = &status["readiness"]["initial_open_outcomes"];
    for stage in [
        "controller",
        "pawn",
        "game_state",
        "player_state",
        "managers",
        "quests",
    ] {
        assert_eq!(initial["settled"][stage], initial["committed"][stage]);
        assert_eq!(initial["awaiting_ack"][stage], 0);
    }
    assert_eq!(initial["settled"]["controller"], 1);
    assert_eq!(initial["sequences_settled"], 1);
    assert_eq!(status["readiness"]["controller_startup_actions_pending"], 0);
    assert_eq!(
        status["readiness"]["controller_startup_sequences_failed"],
        0
    );
    assert_eq!(status["gameplay_ready"], false);
    sigterm(&server);
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    for field in [
        "controller_startup_actions_queued",
        "controller_startup_actions_pending",
        "controller_startup_sequences_failed",
    ] {
        assert_eq!(
            stopped["readiness_before_shutdown"][field],
            status["readiness"][field]
        );
    }
    for field in ["settled", "awaiting_ack", "sequences_settled"] {
        assert_eq!(
            stopped["readiness_before_shutdown"]["initial_open_outcomes"][field],
            status["readiness"]["initial_open_outcomes"][field]
        );
    }
    assert_eq!(
        stopped["readiness_before_shutdown"]["actor_channels_open"],
        status["readiness"]["actor_channels_open"]
    );
    drop(client);
}

#[test]
fn controller_receive_production_retains_metadata_after_disconnect_and_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let (mut client, _) = join_pinned_open(address, profile.pin.network_checksum, 32);
    let _ = send_character_slot_with(&mut client, profile.engine_network_version, 7, false);
    let deadline = Instant::now() + Duration::from_secs(10);
    let observed = loop {
        let event = server.event("status");
        if event["controller_receive"]["fields"]["entries"]
            .as_array()
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry["index"] == 124 && entry["disposition"] == "Recognized")
            })
        {
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "Begin diagnostics never appeared"
        );
    };
    assert_eq!(observed["sessions"]["initialisation_slots_recorded"], 1);
    client.close().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let departed = loop {
        let event = server.event("status");
        if event["sessions"]["closed_by_client"] == 1 {
            break event;
        }
        assert!(Instant::now() < deadline, "client departure never appeared");
    };
    assert_eq!(
        departed["controller_receive"]["fields"],
        observed["controller_receive"]["fields"]
    );
    assert!(observed["pawn_receive"]["fields"]["entries"].is_array());
    assert_eq!(
        departed["pawn_receive"]["fields"],
        observed["pawn_receive"]["fields"]
    );
    assert!(
        serde_json::to_vec(&departed["controller_receive"])
            .unwrap()
            .len()
            <= 16 * 1024
    );
    sigterm(&server);
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    assert_eq!(
        stopped["controller_receive"],
        departed["controller_receive"]
    );
    assert_eq!(stopped["pawn_receive"], departed["pawn_receive"]);
}

#[test]
fn current_release_pawn_receive_records_authored_field_metadata_after_disconnect() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits},
        archive::ByteOrder,
        packet::{BitWriter, Payload},
        pawn_open::PAWN_CHANNEL_INDEX,
        rep_rpc::{BP_ICARUS_PLAYER_CHARACTER_SURVIVAL_FIELD_INDEX_BOUND, FieldHeader},
    };

    let directory = tempfile::tempdir().unwrap();
    let config = pinned_server_config(directory.path(), &release_toml());
    let mut server = spawn_run(&config, &directory.path().join("state"));
    let (address, _) = listening_address(&mut server);
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let (mut client, _) = join_pinned_open(address, profile.pin.network_checksum, 32);

    let mut payload = BitWriter::new();
    payload.write_bit(true);
    let (_, packet_id) = client
        .send_actor_rpc(
            PAWN_CHANNEL_INDEX,
            &FieldHeader {
                index: 78,
                payload: Payload::from_writer(payload),
            },
            BP_ICARUS_PLAYER_CHARACTER_SURVIVAL_FIELD_INDEX_BOUND,
            &ActorChannelCodec {
                engine_net_version: profile.engine_network_version,
                exports_enabled: false,
                has_level: true,
                order: ByteOrder::Little,
                limits: ActorChannelLimits::default(),
            },
        )
        .unwrap();
    let replies = client.collect(Duration::from_secs(3), 32).unwrap();
    assert!(
        replies.acked.contains(&packet_id),
        "pawn field acknowledged"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let observed = loop {
        let event = server.event("status");
        let entries = event["pawn_receive"]["fields"]["entries"].as_array();
        if entries.is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["target"] == "Actor"
                    && entry["index"] == 78
                    && entry["reliable"] == true
                    && entry["disposition"] == "Ignored"
                    && entry["count"] == 1
                    && entry["min_payload_bits"] == 1
                    && entry["max_payload_bits"] == 1
            })
        }) {
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "pawn field diagnostics never appeared"
        );
    };
    assert_eq!(observed["pawn_receive"]["fields"]["overflow"], 0);
    assert_eq!(observed["pawn_receive"]["fields"]["malformed_bunches"], 0);

    client.close().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let departed = loop {
        let event = server.event("status");
        if event["sessions"]["closed_by_client"] == 1 {
            break event;
        }
        assert!(Instant::now() < deadline, "client departure never appeared");
    };
    assert_eq!(departed["pawn_receive"], observed["pawn_receive"]);

    sigterm(&server);
    assert!(server.wait_exit().success());
    let stopped = server.event("stopped");
    assert_eq!(stopped["pawn_receive"], departed["pawn_receive"]);
}

#[test]
fn authored_world_config_is_explicit_strict_and_validated_before_bind() {
    use icarus_bevy::authored_world_bootstrap::AuthoredWorldBootstrap;
    assert!(NetworkConfig::default().authored_world.is_none());
    assert!(
        !toml::to_string(&NetworkConfig::default())
            .unwrap()
            .contains("authored_world")
    );
    let parsed: NetworkConfig = toml::from_str(
        "release_profile = 'config/release.toml'\n[authored_world]\nseed = -7\nseed_initialised = true\nflod_tile_count = 0\n",
    ).unwrap();
    assert_eq!(parsed.authored_world.as_ref().unwrap().seed, -7);
    assert!(parsed.validate().is_ok());
    for body in [
        "seed = 1\nseed_initialised = true", // No implicit tile count.
        "seed = 1\nseed_initialised = true\nflod_tile_count = 0\nunknown = 1",
    ] {
        assert!(toml::from_str::<NetworkConfig>(&format!("[authored_world]\n{body}\n")).is_err());
    }
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    for (count, release, expected) in [
        (-1, true, "tile count must be"),
        (65536, true, "tile count must be"),
        (4096, true, "wire codec limits"),
        (0, false, "requires a release profile"),
    ] {
        let config = NetworkConfig {
            authored_world: Some(AuthoredWorldBootstrap {
                clock: None,
                seed: i32::MIN,
                seed_initialised: false,
                flod_tile_count: count,
            }),
            release_profile: release.then(release_toml),
            ..enabled(occupied.local_addr().unwrap().port())
        };
        let error = format!("{:#}", network::bind(&config).err().unwrap());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("bind the experimental"), "{error}");
    }
}

#[test]
fn authored_world_join_sends_seed_and_flod_without_duplicate_managers() {
    use icarus_bevy::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        experimental::{
            actor_channel::{ActorChannelCodec, read_actor_bunch_body},
            archive::ByteOrder,
            game_state_open::{GAME_STATE_CHANNEL_INDEX, handle},
            manager_open::{FLOD_TILES_HANDLE, ManagerSlot},
            packet::{BitWriter, Payload, read_packet},
            peer_lab::PeerLabAdmission,
            rep_layout::{RepLayoutCodec, RepValue, read_rep_properties},
            sequencing::{PartialBunchReassembler, PartialReceive, reconstruct_reliable_sequence},
        },
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let base_managers = lab_manager_plans(&profile).len();
    let (mut app, address) = server_app(&NetworkConfig {
        authored_world: Some(AuthoredWorldBootstrap {
            clock: None,
            seed: -7,
            seed_initialised: true,
            flod_tile_count: 2,
        }),
        release_profile: Some(release_toml()),
        ..enabled(0)
    });
    assert_eq!(
        app.world().resource::<PeerLab>().manager_open_count(),
        base_managers + 1
    );
    let ((client, datagrams), _) = with_server(&mut app, move || {
        join_pinned_open(address, profile.pin.network_checksum, 32)
    });
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let packet_config = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    // Exports carry the opening header; the following partial contains the
    // body. Reassemble per channel instead of requiring open on the body part.
    let mut partials = std::collections::BTreeMap::new();
    let mut opens = std::collections::BTreeMap::new();
    for bytes in &datagrams {
        for bunch in read_packet(bytes, &packet_config).unwrap().bunches {
            let channel = bunch.header.channel_index;
            let complete = if bunch.header.partial {
                let empty = Payload::from_writer(BitWriter::new());
                let payload = if bunch.header.has_package_map_exports {
                    &empty
                } else {
                    &bunch.payload
                };
                // A reliable continuation can wrap from 1023 to 0 on the wire.
                let raw = bunch.header.reliable_sequence_raw.unwrap();
                let (last, parts) = partials
                    .entry(channel)
                    .or_insert_with(|| (raw, PartialBunchReassembler::new()));
                let sequence = reconstruct_reliable_sequence(raw, *last).unwrap();
                *last = u32::try_from(sequence).unwrap();
                match parts
                    .receive_part(sequence, &bunch.header, payload, Some(65536))
                    .unwrap()
                {
                    PartialReceive::Complete { bunch, .. } => Some(bunch),
                    PartialReceive::Incomplete { .. } => None,
                    PartialReceive::IgnoredUnreliableInitial => panic!("reliable opens expected"),
                }
            } else if !bunch.header.has_package_map_exports {
                Some(bunch)
            } else {
                None
            };
            if let Some(bunch) = complete
                && bunch.header.open
            {
                assert!(
                    opens.insert(channel, bunch).is_none(),
                    "one initial open per channel"
                );
            }
        }
    }
    assert!(partials.values().all(|(_, partial)| !partial.in_progress()));
    let body = opens
        .get(&GAME_STATE_CHANNEL_INDEX)
        .expect("assembled GameState open body");
    assert_eq!(
        sent_game_state_value(&profile, &body.payload, handle::SEED),
        RepValue::Int(-7)
    );
    assert_eq!(
        sent_game_state_value(&profile, &body.payload, handle::SEED_INITIALISED),
        RepValue::Bool(true)
    );
    assert!(
        matches!(sent_game_state_value(&profile, &body.payload, handle::FLOD), RepValue::Object(reference) if reference.guid != 0)
    );
    let flod_channel = network::MANAGER_FIRST_CHANNEL + base_managers as u32;
    let flod_body = opens.get(&flod_channel).expect("assembled FLOD open");
    let codec = RepLayoutCodec {
        actor: ActorChannelCodec {
            engine_net_version: profile.engine_network_version,
            exports_enabled: false,
            has_level: true,
            order: ByteOrder::Little,
            limits: Default::default(),
        },
        checksums: false,
        limits: Default::default(),
    };
    let flod = read_actor_bunch_body(&mut flod_body.payload.reader(), true, &codec.actor).unwrap();
    let plan = profile
        .manager_open_plan(ManagerSlot::Flod, PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    let stream =
        read_rep_properties(&mut flod.blocks[0].payload.reader(), &plan.layout, &codec).unwrap();
    let tiles = stream
        .entries
        .into_iter()
        .find(|entry| entry.handle == FLOD_TILES_HANDLE)
        .expect("FLOD tiles field");
    assert!(matches!(tiles.value, RepValue::DynamicArray(array) if array.count == 2));
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(stats.manager_opens_sent as usize, base_managers + 1);
    assert_eq!(stats.manager_open_errors, 0);
    with_server(&mut app, move || client.close().unwrap());
}

#[test]
fn authored_world_planner_rejects_missing_session_prerequisites() {
    use icarus_bevy::{
        authored_world_bootstrap::AuthoredWorldBootstrap, experimental::peer_lab::PeerLabAdmission,
    };
    let mut profile = ReleaseProfile::load(&release_toml()).unwrap();
    let world = AuthoredWorldBootstrap {
        clock: None,
        seed: i32::MAX,
        seed_initialised: true,
        flod_tile_count: 0,
    };
    let map = PeerLabAdmission::default().map_url;
    assert!(world.plan(&profile, map).is_ok());
    profile.game_state = None;
    let error = format!("{:#}", world.plan(&profile, map).unwrap_err());
    assert!(error.contains("requires a GameState plan"), "{error}");
    let mut profile = ReleaseProfile::load(&release_toml()).unwrap();
    profile.managers = None;
    assert!(world.plan(&profile, map).is_err());
}

/// The pawn open travels as exports plus body. Its final part holds the whole
/// body, including the replicated properties and subobjects.
fn fresh_join_pawn_body(replies: &[Vec<u8>]) -> icarus_bevy::experimental::packet::Bunch {
    use icarus_bevy::experimental::{packet::read_packet, pawn_open::PAWN_CHANNEL_INDEX};
    let to_client = PacketConfig {
        receiver: PacketReceiver::Client,
        ..probe_config().packet
    };
    let open = replies
        .iter()
        .flat_map(|bytes| read_packet(bytes, &to_client).unwrap().bunches)
        .find(|bunch| {
            bunch.header.channel_index == PAWN_CHANNEL_INDEX
                && !bunch.header.has_package_map_exports
        })
        .expect("the pawn open body");
    assert!(open.header.reliable && open.header.partial_final);
    open
}

#[test]
fn installed_row_catalog_without_pak_opens_the_same_fresh_pawn() {
    use icarus_bevy::{
        data_pak::DataPak,
        experimental::{
            actor_channel::{ActorChannelCodec, read_spawn},
            archive::ByteOrder,
        },
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
    };
    use sha2::{Digest, Sha256};

    let directory = tempfile::tempdir().unwrap();
    let staged = directory.path().join("staged.pak");
    let bytes = pak_writer::fresh_join_pak();
    fs::write(&staged, &bytes).unwrap();
    let release = release_toml();
    let profile = ReleaseProfile::load(&release).unwrap();
    let values = FreshPlayerValues {
        walk_speed: 713,
        max_health: 431,
        ..FreshPlayerValues::default()
    };
    let recipe = fresh_player_profile(&mut DataPak::open(&staged).unwrap(), &values).unwrap();
    fs::write(
        directory.path().join("gameplay.json"),
        serde_json::to_vec(&recipe).unwrap(),
    )
    .unwrap();
    let state = directory.path().join("installed-state");
    let official = state.join(network::OFFICIAL_DIR);
    fs::create_dir_all(&official).unwrap();
    let source_record = pak_writer::official_install_record(&bytes, &profile.pin);
    network::publish_official_row_catalog(&official, &staged, source_record.clone()).unwrap();

    let catalog_path = official.join(network::OFFICIAL_ROW_CATALOG);
    let artifact = fs::read(&catalog_path).unwrap();
    let receipt: Value =
        serde_json::from_slice(&fs::read(official.join("install.json")).unwrap()).unwrap();
    for (field, expected) in source_record.as_object().unwrap() {
        assert_eq!(&receipt[field], expected, "{field}");
    }
    assert_eq!(
        receipt["catalog"],
        serde_json::json!({
            "file": "row-identities.json",
            "size": artifact.len(),
            "sha256": icarus_bevy::steam_fetch::hex(&Sha256::digest(&artifact)),
        })
    );
    let catalog = String::from_utf8(artifact).unwrap();
    assert!(catalog.contains("MovementSpeed_+"));
    assert!(!catalog.contains("bIsReplicated"));
    assert!(!catalog.contains("StatsGranted"));

    let config = pinned_server_config(directory.path(), &release);
    let common = format!(
        "{}authored_gameplay = {}\n\
         max_players = 1\n\
         controller_startup = ['restart-pawn']\n\
         spawn = {{ points = [{{ x = 1000, y = -2000.5, z = 30000 }}] }}\n",
        fs::read_to_string(&config).unwrap(),
        toml::Value::String(directory.path().join("gameplay.json").display().to_string())
    );
    let published_pak = official.join(network::OFFICIAL_DATA_PAK);
    let pak_setting = toml::Value::String(published_pak.display().to_string());
    fs::write(&config, format!("{common}data_pak = {pak_setting}\n")).unwrap();
    let run = |state: &std::path::Path| {
        let mut server = spawn_run(&config, state);
        let (address, listening) = listening_address(&mut server);
        assert!(address.ip().is_loopback());
        assert_eq!(listening["release_build_id"], profile.pin.build_id);
        assert_eq!(listening["spawn_points"], 1);
        let (mut client, mut opens) = join_pinned_open(address, profile.pin.network_checksum, 32);
        opens.extend(exchange_profiles(
            &mut client,
            profile.engine_network_version,
            9,
            3,
        ));
        // Observe the only player's record before sending its packet ACK.
        let before = server.wait_for("own record sent", |event| {
            event["event"] == "status"
                && event["sessions"]["connected_player_record_creations_sent"] == 1
        });
        assert_eq!(before["sessions"]["players_finalised"], 1);
        assert_eq!(
            before["sessions"]["connected_player_record_creations_acked"],
            0
        );
        assert_eq!(before["sessions"]["frozen_movement_releases_scheduled"], 0);
        opens.extend(replies(
            client.collect(Duration::from_millis(250), 32).unwrap(),
        ));
        assert!(frozen_movement_updates(&profile, &opens).is_empty());
        client.keepalive().unwrap();
        let released = server.wait_for("movement release sent", |event| {
            event["event"] == "status" && event["sessions"]["frozen_movement_releases_sent"] == 1
        });
        assert_eq!(
            released["sessions"]["connected_player_record_creations_acked"],
            1
        );
        assert_eq!(released["sessions"]["frozen_movement_releases_acked"], 0);
        let updates = replies(client.collect(Duration::from_millis(250), 32).unwrap());
        assert_eq!(frozen_movement_updates(&profile, &updates), [false]);
        client.keepalive().unwrap();
        let after = server.wait_for("movement release acknowledged", |event| {
            event["event"] == "status" && event["sessions"]["frozen_movement_releases_acked"] == 1
        });
        assert_eq!(after["readiness"]["controller_startup_actions_settled"], 1);
        assert_eq!(after["readiness"]["frozen_movement_release"]["settled"], 1);
        assert_eq!(after["sessions"]["active_peers"], 1);
        assert_eq!(after["sessions"]["peers_created"], 1);
        assert_eq!(after["sessions"]["peers_replaced"], 0);
        assert_eq!(after["sessions"]["pawn_spawns_configured"], 1);
        sigterm(&server);
        let stopped = server.event("stopped");
        assert_eq!(stopped["sessions"]["pawn_opens_sent"], 1);
        assert_eq!(stopped["sessions"]["open_errors"], 0);
        assert_eq!(stopped["sessions"]["frozen_movement_release_errors"], 0);
        assert!(server.wait_exit().success());
        (fresh_join_pawn_body(&opens).payload, listening)
    };
    let (from_pak, listening) = run(&directory.path().join("explicit-state"));
    assert_eq!(listening["data_pak"], published_pak.to_str().unwrap());
    assert_eq!(listening["data_pak_source"], "configured");
    assert_eq!(listening.get("row_identity_catalog"), Some(&Value::Null));
    fs::remove_file(published_pak).unwrap();
    assert!(!staged.exists());
    fs::write(&config, common).unwrap();

    let (from_catalog, listening) = run(&state);
    assert_eq!(listening.get("data_pak"), Some(&Value::Null));
    assert_eq!(listening.get("data_pak_source"), Some(&Value::Null));
    assert_eq!(
        listening["row_identity_catalog"],
        catalog_path.to_str().unwrap()
    );
    assert_eq!(from_catalog, from_pak);
    // Both paths could agree on the wrong position. Read what the peer received.
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: Default::default(),
    };
    let spawn = read_spawn(&mut from_catalog.reader(), &codec).unwrap();
    assert_eq!(
        spawn.dynamic.unwrap().location.unwrap().decode(),
        [1000.0, -2000.5, 30_000.0]
    );
}

/// With a data pak and a fresh-player profile written over its catalog
/// (`gameplay_profile`), `run`'s fresh join opens the pawn with the stat
/// container the profile gives (F-839): exactly the five speeds at their
/// stat IDs (F-838, F-1164) with the profile's values, never stat 0 or 3
/// (F-1166), counted in `pawn_open_stats_sent`.
#[test]
fn a_fresh_join_with_tables_opens_the_pawn_with_its_replicated_stats() {
    use icarus_bevy::{
        data_pak::DataPak,
        experimental::{
            actor_channel::{
                ActorChannelCodec, BlockTarget, SubObjectClass, read_actor_bunch_body,
            },
            archive::ByteOrder,
            peer_lab::PeerLabAdmission,
            rep_layout::{RepCommand, RepLayoutCodec, RepValue},
            rep_rpc::{
                FAST_ARRAY_COUNT_CAP, FastArrayItem, FastArrayItemLayout, read_custom_delta_header,
                read_fast_array_delta, read_field_header,
            },
        },
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
    };
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    let pinned = profile.pin.network_checksum;
    let engine = profile.engine_network_version;
    let directory = tempfile::tempdir().unwrap();
    let pak = directory.path().join("data.pak");
    fs::write(&pak, pak_writer::fresh_join_pak()).unwrap();
    let gameplay = directory.path().join("gameplay.json");
    let authored = fresh_player_profile(
        &mut DataPak::open(&pak).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    fs::write(&gameplay, serde_json::to_vec(&authored).unwrap()).unwrap();
    let (mut app, address) = server_app(&NetworkConfig {
        release_profile: Some(release_toml()),
        data_pak: Some(pak),
        authored_gameplay: Some(gameplay),
        ..enabled(0)
    });
    assert_eq!(
        app.world().resource::<PeerLab>().pawn_open_stat_count(),
        Some(5)
    );
    let (replies, _) = with_server(&mut app, move || join_pinned_replies(address, pinned, 8));
    let stats = app.world().resource::<PeerLab>().stats();
    assert_eq!(
        (
            stats.pawn_opens_sent,
            stats.pawn_open_errors,
            stats.pawn_open_stats_sent
        ),
        (1, 0, 5)
    );
    let codec = ActorChannelCodec {
        engine_net_version: engine,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: Default::default(),
    };
    let open = fresh_join_pawn_body(&replies);
    let body = read_actor_bunch_body(&mut open.payload.reader(), true, &codec).unwrap();
    let plan = profile
        .pawn_open_plan(PeerLabAdmission::default().map_url)
        .unwrap()
        .unwrap();
    // The components' blocks follow the actor's, in plan order.
    let stat = body
        .blocks
        .iter()
        .filter(|block| {
            matches!(
                block.target,
                BlockTarget::SubObject {
                    class: SubObjectClass::StablyNamed,
                    ..
                }
            )
        })
        .nth(plan.stat_container)
        .unwrap();
    assert!(!stat.has_rep_layout);
    let mut reader = stat.payload.reader();
    let field = read_field_header(&mut reader, plan.content.stat_container_bound, 1 << 20).unwrap();
    let mut field_reader = field.payload.reader();
    read_custom_delta_header(&mut field_reader, engine, 1).unwrap();
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: Default::default(),
    };
    let delta = read_fast_array_delta(
        &mut field_reader,
        &FastArrayItemLayout::Delta(vec![RepCommand::StatPairRepState]),
        &rep_codec,
        FAST_ARRAY_COUNT_CAP,
    )
    .unwrap();
    assert_eq!(
        (delta.array_replication_key, delta.base_replication_key),
        (5, 0)
    );
    assert!(delta.deleted_ids.is_empty());
    let pairs: Vec<(u32, i32)> = delta
        .changed
        .iter()
        .map(|(_, item)| {
            let FastArrayItem::Delta(item) = item else {
                panic!("delta item");
            };
            let RepValue::StatPairRepState(pair) = item.entries[0].value else {
                panic!("stat pair");
            };
            (pair.stat, pair.value)
        })
        .collect();
    assert_eq!(
        pairs,
        [(58, 600), (61, 900), (65, 300), (69, 300), (73, 450)]
    );
}

#[test]
fn prepared_session_owns_plans_without_acquiring_listener() {
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let config = NetworkConfig {
        enabled: true,
        port: occupied.local_addr().unwrap().port(),
        ..NetworkConfig::default()
    };
    let mut prepared = network::prepare_session(&config, network::peer_lab_config(&config))
        .unwrap()
        .unwrap();
    assert!(prepared.session_mut().lab.local_addr().is_err());
    assert!(prepared.bind().is_err());
    drop(occupied);
    let prepared = network::prepare_session(&config, network::peer_lab_config(&config))
        .unwrap()
        .unwrap();
    let bound = prepared.bind().unwrap();
    assert_eq!(bound.lab.local_addr().unwrap().port(), config.port);
}

#[test]
fn prepared_session_rejects_bad_inputs_without_listener() {
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let declaration = directory.path().join("replication.json");
    fs::write(&declaration, "{}").unwrap();
    for config in [
        NetworkConfig {
            enabled: true,
            max_players: 0,
            ..NetworkConfig::default()
        },
        NetworkConfig {
            enabled: true,
            release_profile: Some(directory.path().join("missing.toml")),
            ..NetworkConfig::default()
        },
        NetworkConfig {
            enabled: true,
            data_pak: Some(directory.path().join("missing.pak")),
            ..NetworkConfig::default()
        },
        NetworkConfig {
            enabled: true,
            authored_replication: Some(declaration),
            ..NetworkConfig::default()
        },
    ] {
        let config = NetworkConfig {
            port: occupied.local_addr().unwrap().port(),
            ..config
        };
        let error = network::prepare_session(&config, network::peer_lab_config(&config))
            .err()
            .expect("invalid input must fail preflight");
        assert!(!format!("{error:#}").contains("bind session listener"));
    }
}

#[test]
fn invalid_owned_plan_and_authored_table_fail_before_occupied_listener() {
    use icarus_bevy::experimental::peer_lab::PeerLabAdmission;
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let config = NetworkConfig {
        enabled: true,
        port: occupied.local_addr().unwrap().port(),
        release_profile: Some(release_toml()),
        ..NetworkConfig::default()
    };
    let mut parameters = network::peer_lab_config(&config);
    parameters.admission = Some(PeerLabAdmission {
        map_url: "invalid-map",
        ..PeerLabAdmission::default()
    });
    let error = network::prepare_session(&config, parameters).err().unwrap();
    assert!(!format!("{error:#}").contains("bind session listener"));
    let pak = directory.path().join("authored.pak");
    fs::write(
        &pak,
        pak_writer::official_pak(&[("Flags/D_SessionFlags.json", b"not-json".to_vec())]),
    )
    .unwrap();
    let gameplay = directory.path().join("authored-gameplay.json");
    fs::write(&gameplay, "{}").unwrap();
    let config = NetworkConfig {
        data_pak: Some(pak),
        authored_gameplay: Some(gameplay),
        ..config
    };
    let error = network::prepare_session(&config, network::peer_lab_config(&config))
        .err()
        .unwrap();
    assert!(!format!("{error:#}").contains("bind session listener"));
    assert!(!directory.path().join("state").exists());
}

#[test]
fn prepared_session_consumes_release_once_despite_later_file_changes() {
    let directory = tempfile::tempdir().unwrap();
    let release = directory.path().join("release.toml");
    fs::copy(release_toml(), &release).unwrap();
    let config = NetworkConfig {
        enabled: true,
        port: 0,
        release_profile: Some(release.clone()),
        ..NetworkConfig::default()
    };
    let mut prepared = network::prepare_session(&config, network::peer_lab_config(&config))
        .unwrap()
        .unwrap();
    let pin = prepared.session_mut().release.clone();
    fs::write(&release, "invalid replacement").unwrap();
    let bound = prepared.bind().unwrap();
    assert_eq!(bound.release, pin);
    assert!(bound.lab.has_game_state_open());
}

#[test]
fn fresh_authored_host_preflight_resolves_one_stable_map_and_prospect() {
    use icarus_bevy::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        data_pak::DataPak,
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
        native_hosting::HostingConfig,
    };
    let directory = tempfile::tempdir().unwrap();
    let pak = directory.path().join("authored.pak");
    fs::write(
        &pak,
        pak_writer::fresh_join_pak_with(&[(
            "Prospects/D_ProspectList.json",
            pak_writer::table_json(&["AuthoredWorkshop"]),
        )]),
    )
    .unwrap();
    let gameplay = directory.path().join("gameplay.json");
    let authored = fresh_player_profile(
        &mut DataPak::open(&pak).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    fs::write(&gameplay, serde_json::to_vec(&authored).unwrap()).unwrap();
    let hosting = HostingConfig {
        query_bind: "127.0.0.1".parse().unwrap(),
        query_port: 27015,
        private_ip: "127.0.0.1".parse().unwrap(),
        seconds: 60,
        name: "Authored workshop".into(),
        map_url: "/Authored/Maps/Workshop".into(),
        prospect_id: "stable-workshop".into(),
        prospect_row: "AuthoredWorkshop".into(),
        lobby_name: "Workshop".into(),
        difficulty: 2,
    };
    let config = NetworkConfig {
        enabled: true,
        release_profile: Some(release_toml()),
        data_pak: Some(pak.clone()),
        authored_gameplay: Some(gameplay),
        hosting: Some(hosting.clone()),
        authored_world: Some(AuthoredWorldBootstrap {
            clock: None,
            seed: 42,
            seed_initialised: true,
            flod_tile_count: 0,
        }),
        ..NetworkConfig::default()
    };
    for _ in 0..2 {
        let mut prepared = network::prepare_session(&config, network::peer_lab_config(&config))
            .unwrap()
            .unwrap();
        prepared.prepare_runtime(60).unwrap();
        let bound = prepared.session_mut();
        assert!(bound.lab.local_addr().is_err());
        assert_eq!(bound.lab.resolved_map_url(), Some(hosting.map_url.as_str()));
        let advert = hosting
            .advert(&config, bound.release.as_ref().unwrap())
            .unwrap();
        assert_eq!(advert.map, bound.lab.resolved_map_url().unwrap());
        assert_eq!(advert.prospect.as_deref(), Some("stable-workshop"));
        assert!(
            prepared.bind().is_err(),
            "hosting cannot fall back to unauthenticated binding"
        );
    }
    let official = directory.path().join(network::OFFICIAL_DIR);
    fs::create_dir_all(&official).unwrap();
    let source_bytes = fs::read(&pak).unwrap();
    network::publish_official_row_catalog(
        &official,
        &pak,
        pak_writer::official_install_record(
            &source_bytes,
            &ReleaseProfile::load(&release_toml()).unwrap().pin,
        ),
    )
    .unwrap();
    fs::remove_file(official.join(network::OFFICIAL_DATA_PAK)).unwrap();
    assert!(!pak.exists());

    let installed = NetworkConfig {
        data_pak: None,
        installed_row_catalog: true,
        ..config.clone()
    };
    let config_file = directory.path().join("installed.toml");
    let server = ServerConfig {
        network: installed.clone(),
        ..Default::default()
    };
    fs::write(&config_file, toml::to_string(&server).unwrap()).unwrap();
    let checked = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("check-config")
        .arg("--config")
        .arg(&config_file)
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let checked: ServerConfig =
        toml::from_str(std::str::from_utf8(&checked.stdout).unwrap()).unwrap();
    assert!(checked.network.installed_row_catalog);
    let (prepared, _) = network::prepare_run_in_data_dir(
        &installed,
        network::peer_lab_config(&installed),
        30,
        directory.path(),
    )
    .unwrap();
    let mut prepared = prepared.unwrap();
    prepared.prepare_runtime(60).unwrap();
    let bound = prepared.session_mut();
    assert!(bound.lab.local_addr().is_err());
    assert_eq!(bound.lab.resolved_map_url(), Some(hosting.map_url.as_str()));
    assert_eq!(
        hosting
            .advert(&installed, bound.release.as_ref().unwrap())
            .unwrap()
            .prospect
            .as_deref(),
        Some("stable-workshop")
    );
    assert!(prepared.bind().is_err());
    let mut invalid = config.clone();
    invalid.hosting.as_mut().unwrap().prospect_row = "MissingAuthoredProspect".into();
    invalid.data_pak = None;
    invalid.installed_row_catalog = true;
    assert!(
        network::prepare_run_in_data_dir(
            &invalid,
            network::peer_lab_config(&invalid),
            30,
            directory.path(),
        )
        .is_err()
    );
    assert!(
        config
            .authored_world
            .as_ref()
            .unwrap()
            .validate_preserved_prospect(true)
            .is_err()
    );
}

#[test]
fn hosting_invalid_preflight_leaves_state_directory_absent() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    let state = directory.path().join("state");
    let game = UdpSocket::bind("127.0.0.1:0").unwrap();
    let query = UdpSocket::bind("127.0.0.1:0").unwrap();
    let authored = format!(
        r#"
[network]
enabled = true
port = {}
release_profile = "missing-authored-release.toml"
data_pak = "missing-authored-catalog.pak"
authored_gameplay = "missing-authored-gameplay.json"
[network.authored_world]
seed = 42
seed_initialised = true
flod_tile_count = 0
[network.hosting]
query_bind = "127.0.0.1"
query_port = {}
private_ip = "127.0.0.1"
seconds = 0
name = "Authored workshop"
map_url = "/Authored/Maps/Workshop"
prospect_id = "stable-workshop"
prospect_row = "AuthoredWorkshop"
lobby_name = "Workshop"
difficulty = 2
"#,
        game.local_addr().unwrap().port(),
        query.local_addr().unwrap().port()
    );
    fs::write(&config, authored).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .arg("run")
        .arg("--config")
        .arg(&config)
        .arg("--data-dir")
        .arg(&state)
        .args(["--max-ticks", "1"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("hosting seconds"), "{stderr}");
    assert!(!stderr.contains("bind hosting"), "{stderr}");
    assert!(!stderr.contains("\"event\":\"started\""), "{stderr}");
    assert!(!state.exists());
}

/// Independently authored rates use the production schema14 preparation/store
/// path. These fixtures do not run a Steam service or an original client.
mod authored_progression {
    use super::*;
    use icarus_bevy::{
        authored_world_bootstrap::{AuthoredClockConfig, AuthoredWorldBootstrap},
        config::PlayerPersistenceConfig,
        data_pak::DataPak,
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
        native_player_runtime::{ConsumptionConfig, PlayerRegistry},
        native_players::{PlayerCheckpoint, PlayerKey},
        persistence::SnapshotStore,
        simulation::{SimulationClock, capture},
    };

    fn inputs() -> (tempfile::TempDir, NetworkConfig) {
        let directory = tempfile::tempdir().unwrap();
        let pak = directory.path().join("authored.pak");
        fs::write(&pak, pak_writer::fresh_join_pak()).unwrap();
        let profile = fresh_player_profile(
            &mut DataPak::open(&pak).unwrap(),
            &FreshPlayerValues::default(),
        )
        .unwrap();
        let recipe = directory.path().join("recipe.json");
        fs::write(&recipe, serde_json::to_vec(&profile).unwrap()).unwrap();
        let config = NetworkConfig {
            player_persistence: Some(PlayerPersistenceConfig {
                prospect_id: "authored-survival".into(),
                map_url: "/Authored/Maps/Workshop".into(),
                prospect_row: "AuthoredWorkshop".into(),
                difficulty: 2,
            }),
            release_profile: Some(ReleaseProfile::fixture_path("3.0.35")),
            data_pak: Some(pak),
            authored_gameplay: Some(recipe),
            authored_world: Some(AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            ..Default::default()
        };
        (directory, config)
    }
    fn prepare(config: &NetworkConfig, hz: u32) -> network::PreparedPlayers {
        network::prepare_run_with_tick_hz(config, network::peer_lab_config(config), hz)
            .unwrap()
            .1
            .unwrap()
    }
    fn rules() -> ConsumptionConfig {
        ConsumptionConfig {
            oxygen: 8,
            water: 3,
            food: 1,
        }
    }

    #[test]
    fn rule_enable_disable_rate_and_actual_frequency_refuse_but_release_only_reopens() {
        let (_directory, mut config) = inputs();
        let omitted = prepare(&config, 7);
        let plain = network::fresh_player_snapshot(Some(&omitted));
        config.player_consumption = Some(rules());
        assert!(network::prepare_run(&config, network::peer_lab_config(&config)).is_err());
        let enabled = prepare(&config, 7);
        let mut refusal = plain.clone();
        let error = network::open_player_snapshot(&mut refusal, Some(&enabled)).unwrap_err();
        assert!(format!("{error:#}").contains("network.player_persistence"));
        assert_eq!(refusal, plain);
        let enabled_snapshot = network::fresh_player_snapshot(Some(&enabled));
        for variant in ["disable", "oxygen", "water", "food", "hz"] {
            let mut changed = config.clone();
            let mut hz = 7;
            match variant {
                "disable" => changed.player_consumption = None,
                "oxygen" => changed.player_consumption.as_mut().unwrap().oxygen += 1,
                "water" => changed.player_consumption.as_mut().unwrap().water += 1,
                "food" => changed.player_consumption.as_mut().unwrap().food += 1,
                "hz" => hz = 8,
                _ => unreachable!(),
            }
            let other = prepare(&changed, hz);
            let mut refused = enabled_snapshot.clone();
            let error = network::open_player_snapshot(&mut refused, Some(&other)).unwrap_err();
            assert!(
                format!("{error:#}").contains("network.player_persistence"),
                "{variant}: {error:#}"
            );
            assert_eq!(refused, enabled_snapshot);
        }
        let state = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(state.path()).unwrap();
        store.save(&enabled_snapshot).unwrap();
        let mut restored = store.load().unwrap().unwrap().snapshot;
        config.release_profile = Some(ReleaseProfile::fixture_path("3.0.36"));
        let next = prepare(&config, 7);
        network::open_player_snapshot(&mut restored, Some(&next)).unwrap();
        assert!(
            restored.native_players.as_ref().unwrap().context()
                == enabled_snapshot.native_players.as_ref().unwrap().context()
        );
    }

    #[test]
    fn depletion_damage_optin_preserves_legacy_digests_and_reopen() {
        use icarus_bevy::native_player_runtime::DepletionDamageConfig;
        use sha2::{Digest, Sha256};
        for inventory_format in [None, Some(1), Some(2)] {
            let (directory, mut config) = inputs();
            if let Some(format) = inventory_format {
                let recipe = directory.path().join("worker-inventory.json");
                let mut value: serde_json::Value = serde_json::from_str(include_str!(
                    "../config/player-inventory-consumables.example.json"
                ))
                .unwrap();
                value["format"] = serde_json::json!(format);
                if format == 1 {
                    value.as_object_mut().unwrap().remove("consumables");
                }
                fs::write(&recipe, serde_json::to_vec(&value).unwrap()).unwrap();
                config.player_inventory = Some(recipe);
            }
            let declaration = config.player_persistence.as_ref().unwrap().clone();
            for consumption in [None, Some(rules())] {
                config.player_consumption = consumption;
                let prepared = prepare(&config, 7);
                let snapshot = network::fresh_player_snapshot(Some(&prepared));
                let context =
                    serde_json::to_value(snapshot.native_players.as_ref().unwrap()).unwrap();
                let bytes = match consumption {
                    None => serde_json::to_vec(&declaration).unwrap(),
                    Some(rates) => {
                        serde_json::to_vec(&("authored_player_rules_v1", &declaration, rates, 7u32))
                            .unwrap()
                    }
                };
                assert_eq!(
                    context["context"]["inputs"]["declaration"],
                    serde_json::json!(<[u8; 32]>::from(Sha256::digest(bytes)))
                );
            }
            let plain = network::fresh_player_snapshot(Some(&prepare(&config, 7)));
            config.player_depletion_damage = Some(DepletionDamageConfig {
                oxygen: 2,
                water: 3,
                food: 4,
            });
            assert!(network::prepare_run(&config, network::peer_lab_config(&config)).is_err());
            let prepared = prepare(&config, 7);
            let enabled = network::fresh_player_snapshot(Some(&prepared));
            let mut refused = plain.clone();
            assert!(network::open_player_snapshot(&mut refused, Some(&prepared)).is_err());
            assert_eq!(refused, plain);
            let root = tempfile::tempdir().unwrap();
            let mut store = SnapshotStore::open(root.path()).unwrap();
            store.save(&enabled).unwrap();
            let disk_before: Vec<_> = fs::read_dir(root.path())
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    (path.clone(), fs::read(path).unwrap())
                })
                .collect();
            for variant in ["remove", "oxygen", "water", "food", "consumption", "hz"] {
                let mut changed = config.clone();
                let mut hz = 7;
                match variant {
                    "remove" => changed.player_depletion_damage = None,
                    "oxygen" => changed.player_depletion_damage.as_mut().unwrap().oxygen += 1,
                    "water" => changed.player_depletion_damage.as_mut().unwrap().water += 1,
                    "food" => changed.player_depletion_damage.as_mut().unwrap().food += 1,
                    "consumption" => changed.player_consumption.as_mut().unwrap().food += 1,
                    "hz" => hz = 8,
                    _ => unreachable!(),
                }
                let mut restored = store.load().unwrap().unwrap().snapshot;
                let loaded_before = restored.clone();
                assert!(
                    network::open_player_snapshot(&mut restored, Some(&prepare(&changed, hz)))
                        .is_err(),
                    "{variant}"
                );
                assert_eq!(restored, loaded_before);
                for (path, bytes) in &disk_before {
                    assert_eq!(&fs::read(path).unwrap(), bytes);
                }
            }
            config.player_consumption = None;
            assert!(config.validate().is_err());
            assert!(
                network::prepare_run_with_tick_hz(&config, network::peer_lab_config(&config), 7)
                    .is_err()
            );
        }
    }

    /// `pause_when_empty` with no joined session: the authored clock sample,
    /// consumption debit and durable tick stay exactly where a reopened store
    /// left them, however many fixed steps run. Native policy, carried from
    /// other builds' empty clocks (F-1271, F-895), not the pinned release.
    #[test]
    fn pause_when_empty_freezes_reopened_authored_clock_and_consumption() {
        let (_directory, mut network) = inputs();
        network.player_consumption = Some(rules());
        network.authored_world.as_mut().unwrap().clock = Some(AuthoredClockConfig {
            initial_minute: 600,
            seconds_per_day: 3600,
            tick_hz: 7,
        });
        let prepared = prepare(&network, 7);
        let snapshot = network::fresh_player_snapshot(Some(&prepared));
        let key = PlayerKey::new(76_561_197_960_265_770, 3).unwrap();
        let initial = PlayerCheckpoint {
            location_cm: [10.0, 20.0, 30.0],
            vitals: prepared.initial_vitals,
        };
        let activate = |app: &mut App, epoch| {
            let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
            registry.reserve(key, epoch, initial).unwrap();
            registry.activate(epoch).unwrap();
        };
        let off = ServerConfig {
            tick_hz: 7,
            network: network.clone(),
            ..Default::default()
        };
        let mut running = build_app(&off, &snapshot).unwrap();
        activate(&mut running, 1);
        for _ in 0..3 {
            running.world_mut().run_schedule(FixedUpdate);
        }
        let saved = capture(running.world_mut()).unwrap();
        assert_eq!(saved.tick, 3, "option off: ticks advance");
        let state = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(state.path()).unwrap();
        store.save(&saved).unwrap();
        let mut restored = store.load().unwrap().unwrap().snapshot;
        network::open_player_snapshot(&mut restored, Some(&prepared)).unwrap();

        let mut paused = network.clone();
        let declaration = paused.player_persistence.clone().unwrap();
        paused.enabled = true;
        paused.port = 17_777;
        paused.pause_when_empty = true;
        paused.hosting = Some(icarus_bevy::native_hosting::HostingConfig {
            query_bind: "127.0.0.1".parse().unwrap(),
            query_port: 27_015,
            private_ip: "127.0.0.1".parse().unwrap(),
            seconds: 60,
            name: "Authored workshop".into(),
            map_url: declaration.map_url,
            prospect_id: declaration.prospect_id,
            prospect_row: declaration.prospect_row,
            lobby_name: "Workshop".into(),
            difficulty: declaration.difficulty,
        });
        let on = ServerConfig {
            tick_hz: 7,
            network: paused,
            ..Default::default()
        };
        let mut reopened = build_app(&on, &restored).unwrap();
        // An active registry player is not a joined session: still paused.
        activate(&mut reopened, 2);
        let before = capture(reopened.world_mut()).unwrap();
        assert_eq!(before.tick, 3, "reopen keeps the saved tick");
        for _ in 0..20 {
            reopened.world_mut().run_schedule(FixedUpdate);
        }
        let after = capture(reopened.world_mut()).unwrap();
        assert_eq!(after, before, "nothing advanced while empty");
        let clock = network
            .authored_world
            .as_ref()
            .unwrap()
            .clock
            .as_ref()
            .unwrap()
            .prepare()
            .unwrap();
        assert_eq!(
            clock.sample(after.tick).to_bits(),
            clock.sample(saved.tick).to_bits(),
            "authored time of day bit-identical"
        );
        // A second save and reopen of the frozen world keeps tick 3.
        store.save(&after).unwrap();
        assert_eq!(store.load().unwrap().unwrap().snapshot.tick, 3);
    }

    #[test]
    fn durable_seven_hz_resume_preserves_fractional_debit_and_clock_phase() {
        let (_directory, mut network) = inputs();
        network.player_consumption = Some(rules());
        network.authored_world.as_mut().unwrap().clock = Some(AuthoredClockConfig {
            initial_minute: 1439,
            seconds_per_day: 3600,
            tick_hz: 7,
        });
        assert!(network::prepare_run(&network, network::peer_lab_config(&network)).is_err());
        assert!(
            network::prepare_run_with_tick_hz(&network, network::peer_lab_config(&network), 8)
                .is_err()
        );
        let prepared = prepare(&network, 7);
        let mut snapshot = network::fresh_player_snapshot(Some(&prepared));
        let mut registry = PlayerRegistry::new(
            snapshot.native_players.take().unwrap(),
            &prepared.context,
            8,
        )
        .unwrap();
        let key = PlayerKey::new(76_561_197_960_265_770, 3).unwrap();
        let initial = PlayerCheckpoint {
            location_cm: [10.0, 20.0, 30.0],
            vitals: prepared.initial_vitals,
        };
        registry.reserve(key, 1, initial).unwrap();
        registry.activate(1).unwrap();
        snapshot.native_players = Some(registry.snapshot());
        let config = ServerConfig {
            tick_hz: 7,
            network: network.clone(),
            ..Default::default()
        };
        let mut uninterrupted = build_app(&config, &snapshot).unwrap();
        uninterrupted
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .reserve(key, 1, initial)
            .unwrap();
        uninterrupted
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .activate(1)
            .unwrap();
        for _ in 0..3 {
            uninterrupted.world_mut().run_schedule(FixedUpdate);
        }
        let saved = capture(uninterrupted.world_mut()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(directory.path()).unwrap();
        store.save(&saved).unwrap();
        let mut restored = store.load().unwrap().unwrap().snapshot;
        network::open_player_snapshot(&mut restored, Some(&prepared)).unwrap();
        let mut resumed = build_app(&config, &restored).unwrap();
        // Returning reservations remain inactive; explicit activation resumes the
        // next interval, with durable tick3 supplying the fractional remainder.
        resumed
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .reserve(key, 2, initial)
            .unwrap();
        assert!(
            resumed
                .world()
                .resource::<PlayerRegistry>()
                .activated_epochs()
                .is_empty()
        );
        resumed
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .activate(2)
            .unwrap();
        for _ in 3..11 {
            uninterrupted.world_mut().run_schedule(FixedUpdate);
            resumed.world_mut().run_schedule(FixedUpdate);
        }
        let continuous = capture(uninterrupted.world_mut()).unwrap();
        let reloaded = capture(resumed.world_mut()).unwrap();
        assert_eq!(continuous, reloaded);
        assert_eq!(resumed.world().resource::<SimulationClock>().tick, 11);
        let clock = network
            .authored_world
            .as_ref()
            .unwrap()
            .clock
            .as_ref()
            .unwrap()
            .prepare()
            .unwrap();
        assert_eq!(clock.sample(saved.tick), clock.sample(3));
        assert_eq!(clock.sample(reloaded.tick), clock.sample(11));
        let actual = reloaded
            .native_players
            .as_ref()
            .unwrap()
            .projection(key)
            .unwrap()
            .checkpoint;
        assert_eq!(actual.vitals.oxygen, (initial.vitals.oxygen - 12).max(0));
        assert_eq!(actual.vitals.water, (initial.vitals.water - 4).max(0));
        assert_eq!(actual.vitals.food, (initial.vitals.food - 1).max(0));
    }

    #[test]
    fn current_release_consumption_off_control_and_food_debit() {
        let (_directory, mut network) = inputs();
        network.release_profile = Some(release_toml());
        network.authored_world.as_mut().unwrap().clock = Some(AuthoredClockConfig {
            initial_minute: 480,
            seconds_per_day: 3600,
            tick_hz: 7,
        });
        let key = PlayerKey::new(76_561_197_960_265_770, 3).unwrap();

        let run = |network: NetworkConfig| {
            let prepared = prepare(&network, 7);
            let snapshot = network::fresh_player_snapshot(Some(&prepared));
            let config = ServerConfig {
                tick_hz: 7,
                network,
                ..Default::default()
            };
            let mut app = build_app(&config, &snapshot).unwrap();
            {
                let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
                registry
                    .reserve(
                        key,
                        1,
                        PlayerCheckpoint {
                            location_cm: [10.0, 20.0, 30.0],
                            vitals: prepared.initial_vitals,
                        },
                    )
                    .unwrap();
                registry.activate(1).unwrap();
            }
            for _ in 0..7 {
                app.world_mut().run_schedule(FixedUpdate);
            }
            let snapshot = capture(app.world_mut()).unwrap();
            snapshot
                .native_players
                .unwrap()
                .projection(key)
                .unwrap()
                .checkpoint
                .vitals
        };

        let control = run(network.clone());
        assert_eq!(control.food, control.max_food);

        network.player_consumption = Some(ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 1,
        });
        let food = run(network);
        assert_eq!(food.food, food.max_food - 1);
    }
}
