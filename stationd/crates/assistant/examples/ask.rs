//! Prints how each phrase is answered by the config of a directory. Nothing is
//! done on the speaker, but the models, Alice and the tools are the real ones.
//!
//! `cargo run -p stationd-assistant --features testing --example ask -- DIR PHRASE...`

use std::path::Path;

use stationd_assistant::{Config, config, testing};
use stationd_cloud::Cloud;
use stationd_core::Profile;
use stationd_core::testing::Recorder;
use stationd_helpers::gate::Gate;
use stationd_providers::Engines;
use stationd_skills::{Deps, Skills, ha_access};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, phrases @ ..] = &args[..] else {
        eprintln!("usage: ask DIR PHRASE...");
        std::process::exit(2);
    };
    let dir = Path::new(dir);
    let (config, problems) = Config::load(dir);
    for problem in problems {
        eprintln!("{}", problem.text);
    }
    let (tz, on) = (config::timezone(dir, &config), config.alice.enabled);
    let speaker = Recorder::new();
    let profile = Profile::load(dir);
    let cloud = Cloud::start(dir, profile, Gate::new(), speaker.clone(), &tz, on);
    let homes = ha_access(&config.values(), dir);
    let engines = Engines::new(config.engines(), dir, homes);
    let deps = Deps {
        dir: dir.to_owned(),
        skills_dir: dir.join(&config.skills_dir),
        engines: engines.clone(),
        cloud: cloud.clone(),
        speaker: speaker.clone(),
        tz,
    };
    let skills = Skills::load(config.values(), deps);
    let assistant = testing::assistant(dir, engines, skills, cloud, speaker.clone());
    for phrase in phrases {
        let turn = testing::ask(&assistant, phrase).await;
        println!(
            "[{phrase}] {:?} in {} ms: {}",
            turn.by, turn.ms, turn.answer
        );
        for step in &turn.steps {
            println!(
                "  {:?} {} {} ms: {}",
                step.stage, step.title, step.ms, step.text
            );
        }
        if !turn.error.is_empty() {
            println!("  {}", turn.error);
        }
        for (command, _) in speaker.sent() {
            println!("  {command:?}");
        }
    }
}
