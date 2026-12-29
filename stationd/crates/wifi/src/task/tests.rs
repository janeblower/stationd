use std::sync::MutexGuard;

use stationd_helpers::lock;

use super::*;
use crate::change;
use crate::fake::{self, Fake};

const HOME: (&str, &str) = ("Home", "homepass");
const OTHER: (&str, &str) = ("Other", "otherpass");
const CONFIG: &str = "/data/wpa_supplicant.conf";

struct Rig {
    jobs: mpsc::UnboundedSender<Job>,
    state: watch::Receiver<State>,
    wpa: Fake,
    quit: oneshot::Sender<oneshot::Sender<()>>,
}

fn rig_on(wpa: Fake) -> Rig {
    let (tx, state) = watch::channel(State::default());
    let (jobs, rx) = mpsc::unbounded_channel();
    let (quit, quitting) = oneshot::channel();
    let ap = Ap {
        ssid: "Station-setup-42E2".into(),
        password: "12345678".into(),
    };
    let machine = Machine::new(wpa.clone(), ap, tx, Path::new("dir"), "RU");
    tokio::spawn(machine.run(rx, quitting));
    Rig {
        jobs,
        state,
        wpa,
        quit,
    }
}

fn rig(known: &[(&str, &str)], air: &[(&str, &str)]) -> Rig {
    let wpa = fake::wpa(known, air).system;
    lock(&wpa).region = "RU".into();
    rig_on(wpa)
}

impl Rig {
    fn fake(&self) -> MutexGuard<'_, fake::State> {
        lock(&self.wpa)
    }

    async fn wait(&mut self, mode: Mode) -> State {
        let there = self.state.wait_for(|s| s.mode == mode);
        let there = tokio::time::timeout(Duration::from_secs(3600), there).await;
        there.expect("mode in time").unwrap().clone()
    }

    fn change(&self, change: Change) {
        self.jobs.send(Job::Ask(Ask::Change(change))).unwrap();
    }

    fn toggle(&self) {
        self.jobs.send(Job::Ask(Ask::Toggle)).unwrap();
    }

    /// How `change` ended, on a client.
    async fn changed(&mut self, change: Change) -> String {
        minutes(1).await;
        self.state.mark_unchanged();
        self.change(change);
        self.state.changed().await.unwrap();
        self.wait(Mode::Client).await.note.unwrap()
    }

    async fn shut_down(self) -> Fake {
        let (done, ended) = oneshot::channel();
        self.quit.send(done).unwrap();
        ended.await.unwrap();
        self.wpa
    }
}

async fn minutes(n: u64) {
    tokio::time::sleep(Duration::from_secs(60 * n)).await;
}

fn switch_to(ssid: &str, password: &str) -> Change {
    Change::Save {
        id: None,
        ssid: ssid.into(),
        password: Some(password.into()),
        priority: None,
        connect: true,
    }
}

#[tokio::test(start_paused = true)]
async fn without_the_internet_nothing_is_done() {
    // Nobody but the gateway is ever asked, so this is all of it.
    let rig = rig(&[HOME], &[HOME]);
    minutes(120).await;
    let fake = rig.fake();
    assert_eq!(fake.runs, Vec::<String>::new());
    assert_eq!(fake.asked("STATUS"), fake.requests.len(), "only looked");
    assert!(
        fake.probed
            .iter()
            .all(|to| to.to_string() == "192.168.1.1:53")
    );
}

#[tokio::test(start_paused = true)]
async fn a_dead_supplicant_is_started_as_the_boot_does() {
    let mut rig = rig(&[HOME], &[HOME]);
    minutes(1).await;
    rig.fake().stopped = true;
    minutes(1).await;
    assert_eq!(rig.fake().here(), Some("Home"));
    assert_eq!(rig.fake().ran("setsid /etc/init.d/S40wifi restart"), 1);
    assert_eq!(rig.fake().ran("setsid /etc/init.d/S41dhcpcd restart"), 1);
    assert_eq!(rig.wait(Mode::Client).await.note, None);
}

#[tokio::test(start_paused = true)]
async fn a_dead_gateway_is_repaired_layer_by_layer() {
    let rig = rig(&[HOME], &[HOME]);
    rig.fake().gateway_dead = true;
    minutes(15).await;
    let fake = rig.fake();
    assert_eq!(fake.asked("REASSOCIATE"), 1);
    assert_eq!(
        fake.runs,
        [
            "setsid /etc/init.d/S41dhcpcd restart",
            "setsid sh -c ip link set wlan0 down; sleep 1; ip link set wlan0 up",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_downed_link_is_raised_at_once() {
    let rig = rig(&[HOME], &[HOME]);
    let flags = "/sys/class/net/wlan0/flags".to_owned();
    rig.fake().files.insert(flags, "0x1002\n".into());
    tokio::time::sleep(TICK).await;
    assert_eq!(rig.fake().runs[0], "ip link set wlan0 up");
}

#[tokio::test(start_paused = true)]
async fn while_a_release_is_tried_nothing_touches_wlan0() {
    let wpa = fake::wpa(&[HOME], &[]).system;
    for file in ["trial", "trial.booted"] {
        let path = Path::new("dir").join(file).display().to_string();
        lock(&wpa).files.insert(path, String::new());
    }
    let mut rig = rig_on(wpa);
    minutes(60).await;
    rig.toggle();
    let refused = rig.state.wait_for(|s| s.note.is_some()).await.unwrap();
    assert_eq!(refused.mode, Mode::Client);
    drop(refused);
    assert_eq!(rig.fake().runs, Vec::<String>::new());
    assert_eq!(rig.fake().requests, Vec::<String>::new());
    // Confirmed: the region is set and the setup network may come up.
    let path = Path::new("dir").join("trial").display().to_string();
    rig.fake().files.remove(&path);
    rig.wait(Mode::Setup).await;
    assert_eq!(rig.fake().region, "RU");
}

#[tokio::test(start_paused = true)]
async fn a_reboot_is_the_last_resort_and_a_rare_one() {
    let wpa = fake::wpa(&[HOME], &[HOME]).system;
    lock(&wpa).stopped = true;
    lock(&wpa).start_fails = true;
    let uptime = |s: &str| {
        let mut fake = lock(&wpa);
        fake.files
            .insert("/proc/uptime".into(), format!("{s} 1.0\n"));
        fake.files.insert(WIFI_SCRIPT.into(), String::new());
    };
    uptime("3000.12");
    let rig = rig_on(wpa.clone());
    minutes(40).await;
    assert_eq!(rig.fake().ran("reboot"), 0, "booted an hour ago");
    uptime("30000.12");
    minutes(1).await;
    assert!(rig.fake().ran("reboot") > 0);
}

#[tokio::test(start_paused = true)]
async fn a_typo_in_the_password_of_the_network_joined_is_never_saved() {
    let mut rig = rig(&[HOME], &[HOME]);
    rig.fake().files.insert(CONFIG.into(), "as it was".into());
    let edit = |password| change::save("Home", Some(password));
    let note = rig.changed(edit("homepasz")).await;
    assert!(note.contains("прежние сети возвращены"), "{note}");
    assert_eq!(rig.fake().here(), Some("Home"));
    assert_eq!(rig.fake().asked("SAVE_CONFIG"), 0);

    // The router got a new password, then the speaker does.
    rig.fake().set_air(&[("Home", "newpass1")]);
    let note = rig.changed(edit("newpass1")).await;
    assert_eq!(note, "Подключено к «Home»");
    let fake = rig.fake();
    assert_eq!(fake.saved[&0].fields["psk"], "\"newpass1\"");
    assert_eq!(fake.files[&format!("{CONFIG}.stationd.bak")], "as it was");
    assert!(!fake.requests.iter().any(|r| r.contains("newpass1")));
}

#[tokio::test(start_paused = true)]
async fn a_switch_is_saved_with_the_rest_enabled_or_taken_back() {
    let mut rig = rig(&[HOME], &[HOME]);
    let note = rig.changed(switch_to(OTHER.0, OTHER.1)).await;
    assert!(note.starts_with("Не удалось подключиться к «Other»"));
    assert_eq!(rig.fake().here(), Some("Home"));
    assert_eq!(rig.fake().asked("SAVE_CONFIG"), 0, "the file is untouched");

    rig.fake().set_air(&[HOME, OTHER]);
    let note = rig.changed(switch_to(OTHER.0, OTHER.1)).await;
    assert_eq!(note, "Подключено к «Other»");
    let fake = rig.fake();
    assert_eq!(fake.here(), Some("Other"));
    assert_eq!(fake.saved.len(), 2);
    assert!(fake.saved.values().all(|n| !n.disabled));
    assert!(!fake.files.contains_key(UNSAVED));
}

#[tokio::test(start_paused = true)]
async fn a_change_that_moves_nobody_does_not_drop_the_connection() {
    let mut rig = rig(&[HOME], &[HOME]);
    let note = rig.changed(Change::Remove { id: 7 }).await;
    assert_eq!(note, "Не сделано: нет сети 7");
    let priority = Change::Save {
        id: Some(0),
        ssid: "Home".into(),
        password: None,
        priority: Some(9),
        connect: false,
    };
    assert_eq!(rig.changed(priority).await, "Сохранено");
    let fake = rig.fake();
    assert_eq!(fake.saved[&0].fields["priority"], "9");
    for cmd in ["RECONFIGURE", "SELECT_NETWORK", "DISABLE_NETWORK"] {
        assert_eq!(fake.asked(cmd), 0, "{cmd}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_network_brings_up_setup_and_a_new_one_ends_it() {
    let mut rig = rig(&[HOME], &[]);
    let started = Instant::now();
    let state = rig.wait(Mode::Setup).await;
    assert!(started.elapsed() >= LOST);
    assert_eq!(state.password.as_deref(), Some("12345678"));
    // A wrong password: the speaker comes back as the setup network.
    rig.fake().set_air(&[OTHER]);
    rig.change(switch_to(OTHER.0, "wrongpass"));
    rig.wait(Mode::Trying).await;
    let state = rig.wait(Mode::Setup).await;
    assert!(state.note.unwrap().starts_with("Не удалось"));
    assert_eq!(rig.fake().saved.len(), 1, "nothing saved");
    rig.change(switch_to(OTHER.0, OTHER.1));
    let state = rig.wait(Mode::Client).await;
    assert_eq!(state.note.as_deref(), Some("Подключено к «Other»"));
    assert_eq!(state.password, None);
    let fake = rig.fake();
    assert_eq!(fake.saved.len(), 2);
    assert_eq!(fake.here(), Some("Other"));
    assert!(
        !fake
            .requests
            .iter()
            .any(|r| r.contains(OTHER.1) || r.contains("wrongpass"))
    );
}

#[tokio::test(start_paused = true)]
async fn a_network_only_saved_does_not_end_the_setup_but_is_known_then() {
    let mut rig = rig(&[], &[]);
    rig.wait(Mode::Setup).await;
    rig.change(change::save(OTHER.0, Some(OTHER.1)));
    rig.wait(Mode::Trying).await;
    let state = rig.wait(Mode::Setup).await;
    assert_eq!(state.note.as_deref(), Some("Сохранено"));
    rig.fake().set_air(&[OTHER]);
    rig.wait(Mode::Client).await;
    assert_eq!(rig.fake().here(), Some(OTHER.0));
}

#[tokio::test(start_paused = true)]
async fn a_router_that_was_here_is_waited_for_longer() {
    let mut rig = rig(&[HOME], &[HOME]);
    minutes(1).await;
    rig.fake().set_air(&[]);
    let gone = Instant::now();
    rig.wait(Mode::Setup).await;
    assert!(gone.elapsed() >= LOST_NEAR);
}

#[tokio::test(start_paused = true)]
async fn the_button_toggles_the_setup_network() {
    let mut rig = rig(&[HOME], &[HOME]);
    rig.toggle();
    rig.wait(Mode::Setup).await;
    rig.toggle();
    rig.wait(Mode::Client).await;
    assert_eq!(rig.fake().here(), Some("Home"));
}

#[tokio::test(start_paused = true)]
async fn the_setup_network_makes_way_unless_a_person_uses_it() {
    let mut rig = rig(&[HOME], &[]);
    rig.wait(Mode::Setup).await;
    let up = Instant::now();
    rig.fake().set_air(&[HOME]);
    rig.wait(Mode::Client).await;
    assert_eq!(up.elapsed().as_secs() / 60, AP_IDLE.as_secs() / 60);

    rig.toggle();
    rig.wait(Mode::Setup).await;
    let up = Instant::now();
    let jobs = rig.jobs.clone();
    tokio::spawn(async move {
        while jobs.send(Job::PageUsed).is_ok() {
            minutes(1).await;
        }
    });
    rig.wait(Mode::Client).await;
    assert_eq!(up.elapsed().as_secs() / 60, AP_LONGEST.as_secs() / 60);
}

#[tokio::test(start_paused = true)]
async fn a_setup_network_that_cannot_work_is_tried_once() {
    let mut rig = rig(&[HOME], &[]);
    rig.fake().no_ap_mode = true;
    let failed = rig.state.wait_for(|s| s.note.is_some()).await.unwrap();
    assert!(failed.note.as_ref().unwrap().contains("не поднялась"));
    drop(failed);
    minutes(9).await;
    assert_eq!(rig.fake().ran("hostapd -B"), 1);
    // What is left is to mend the search itself.
    minutes(5).await;
    assert!(rig.fake().asked("RECONFIGURE") > 0);
}

#[tokio::test(start_paused = true)]
async fn the_end_of_stationd_leaves_a_client() {
    let mut up = rig(&[HOME], &[HOME]);
    up.toggle();
    up.wait(Mode::Setup).await;
    let state = up.state.clone();
    let wpa = up.shut_down().await;
    assert_eq!(lock(&wpa).here(), Some("Home"));
    assert_eq!(state.borrow().mode, Mode::Client);

    let mut trying = rig(&[HOME], &[HOME]);
    trying.change(switch_to("Nowhere", "password"));
    trying.wait(Mode::Trying).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(trying.fake().here(), None);
    let wpa = trying.shut_down().await;
    assert_eq!(lock(&wpa).here(), Some("Home"));

    let idle = rig(&[HOME], &[HOME]);
    minutes(1).await;
    let wpa = idle.shut_down().await;
    assert_eq!(lock(&wpa).runs, Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn what_a_killed_stationd_left_is_undone_at_the_start() {
    let tried = fake::wpa(&[HOME, OTHER], &[HOME]);
    tried.system.write(UNSAVED, b"").await.unwrap();
    tried.ok("SELECT_NETWORK 1").await.unwrap();
    let mut rig = rig_on(tried.system);
    rig.wait(Mode::Client).await;
    minutes(1).await;
    assert_eq!(rig.fake().here(), Some("Home"));
    assert!(!rig.fake().files.contains_key(UNSAVED));

    let up = fake::wpa(&[HOME], &[HOME]);
    let ap = Ap {
        ssid: "Station-setup-42E2".into(),
        password: "12345678".into(),
    };
    up.raise(&ap).await.unwrap();
    let rig = rig_on(up.system);
    minutes(1).await;
    assert_eq!(rig.fake().here(), Some("Home"));
}
