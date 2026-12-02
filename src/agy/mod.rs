mod launch;
pub mod quota;

pub use launch::{FEED_VAR, Feed, GUARD_VAR, RESUME_PROMPT, command, feed_file, interactive, store_feed, waiting};

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shared::hidden;
use crate::shared::payload::{Payload, Quota};
use crate::shared::state::write_atomic;
use crate::shared::telemetry;

const FILE: &str = "agy-quota-groups.json";
const TIMEOUT: Duration = Duration::from_secs(60);
const MODELS_PREFIX: &str = "Models within this group:";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Groups {
    pub fetched_at: u64,
    pub groups: Vec<Group>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub models: Vec<String>,
    pub buckets: Vec<Bucket>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub id: String,
    pub window: String,
}

impl Groups {
    pub fn group_for(&self, model: &str) -> Option<&Group> {
        let model = words(model);
        self.groups
            .iter()
            .filter_map(|group| {
                let best = group
                    .models
                    .iter()
                    .chain([&group.name])
                    .map(|candidate| words(candidate))
                    .filter_map(|candidate| {
                        let within =
                            |a: &[String], b: &[String]| !a.is_empty() && a.iter().all(|word| b.contains(word));
                        let forward = within(&candidate, &model);
                        (forward || within(&model, &candidate)).then_some((forward, candidate.len().min(model.len())))
                    })
                    .max()?;
                Some((best, group))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, group)| group)
    }
}

pub fn load(dir: &Path) -> Option<Groups> {
    telemetry::read_json("agy.groups", &dir.join(FILE))
}

pub fn refresh(dir: &Path, now: u64) -> Result<Payload, String> {
    let mut child = hidden(Command::new("agy"))
        .args(["-p", "/usage", "--output-format", "json"])
        .current_dir(env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start agy: {err}"))?;
    let output = collect(&mut child)?;
    let value: Value = serde_json::from_slice(&output).map_err(|err| format!("unreadable agy /usage output: {err}"))?;
    let groups = Groups { fetched_at: now, groups: parse(&value) };
    if groups.groups.is_empty() {
        return Err("agy /usage returned no quota groups".to_owned());
    }
    let json = serde_json::to_vec(&groups).map_err(|err| err.to_string())?;
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    write_atomic(&dir.join(FILE), &json).map_err(|err| err.to_string())?;
    Ok(quotas(&value))
}

fn quotas(value: &Value) -> Payload {
    let quota: BTreeMap<String, Quota> = value["command"]["data"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| group["buckets"].as_array())
        .flatten()
        .filter_map(|bucket| Some((bucket["id"].as_str()?.to_owned(), Quota::deserialize(bucket).ok()?)))
        .collect();
    Payload { product: Some("antigravity".to_owned()), quota: Some(quota), ..Payload::default() }.validated()
}

fn collect(child: &mut Child) -> Result<Vec<u8>, String> {
    let mut stdout = child.stdout.take().ok_or("agy stdout unavailable")?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < TIMEOUT => thread::sleep(Duration::from_millis(200)),
            Ok(None) => {
                telemetry::logged("agy.usage", child.kill().and_then(|()| child.wait()));
                return Err(format!("agy /usage took longer than {}s", TIMEOUT.as_secs()));
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    reader.join().map_err(|_| "agy output reader failed".to_owned())?.map_err(|err| err.to_string())
}

fn parse(value: &Value) -> Vec<Group> {
    value["command"]["data"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| {
            let name = group["name"].as_str()?.to_owned();
            let models = group["description"]
                .as_str()
                .and_then(|text| text.strip_prefix(MODELS_PREFIX))
                .map(|list| list.split(',').map(|model| model.trim().to_owned()).filter(|m| !m.is_empty()).collect())
                .unwrap_or_default();
            let buckets = group["buckets"]
                .as_array()?
                .iter()
                .filter_map(|bucket| {
                    Some(Bucket {
                        id: bucket["id"].as_str()?.to_owned(),
                        window: bucket["window"].as_str()?.to_owned(),
                    })
                })
                .collect();
            Some(Group { name, models, buckets })
        })
        .collect()
}

fn words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const USAGE: &str = r#"{"command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","description":"Models within this group: Gemini Flash, Gemini Pro",
         "buckets":[{"id":"gemini-weekly","window":"weekly"},{"id":"gemini-5h","window":"5h"}]},
        {"name":"Claude and GPT models","description":"Models within this group: Claude Opus, Claude Sonnet, GPT-OSS",
         "buckets":[{"id":"3p-weekly","window":"weekly"},{"id":"3p-5h","window":"5h","disabled":true}]},
        {"name":"Gemini 4 Argon","description":"For paid Pro plans, Argon quota is separate.",
         "buckets":[{"id":"gemini-argon-wtu-weekly","window":"weekly"}]}]}}}"#;

    fn groups() -> Groups {
        Groups { fetched_at: 0, groups: parse(&serde_json::from_str(USAGE).unwrap()) }
    }

    #[test]
    fn parses_the_official_groups() {
        let groups = groups();
        assert_eq!(groups.groups.len(), 3);
        assert_eq!(groups.groups[1].models, ["Claude Opus", "Claude Sonnet", "GPT-OSS"]);
        assert!(groups.groups[2].models.is_empty());
        assert_eq!(
            groups.groups[2].buckets,
            [Bucket { id: "gemini-argon-wtu-weekly".into(), window: "weekly".into() }]
        );
    }

    #[test]
    fn each_model_maps_to_the_group_agy_lists_it_in() {
        let groups = groups();
        let name = |model: &str| groups.group_for(model).map(|g| g.name.clone());
        assert_eq!(name("Gemini 3.8 Flash (High)").as_deref(), Some("Gemini Models"));
        assert_eq!(name("Gemini 3.1 Pro (Low)").as_deref(), Some("Gemini Models"));
        assert_eq!(name("Gemini 4 Argon (Medium)").as_deref(), Some("Gemini 4 Argon"));
        assert_eq!(name("Claude Sonnet 4.6 (Thinking)").as_deref(), Some("Claude and GPT models"));
        assert_eq!(name("GPT-OSS 120B (Medium)").as_deref(), Some("Claude and GPT models"));
        assert_eq!(name("Mystery Model"), None);
        let orchestrated = Groups {
            fetched_at: 0,
            groups: vec![Group {
                name: "Gemini Models".into(),
                models: vec!["Gemini 4 Neon".into(), "Orchestrator (Neon)".into()],
                buckets: vec![],
            }],
        };
        assert_eq!(orchestrated.group_for("Orchestrator").map(|g| g.name.as_str()), Some("Gemini Models"));
    }

    #[test]
    fn usage_buckets_become_quota_readings() {
        let value: Value = serde_json::from_str(&USAGE.replace(
            r#"{"id":"gemini-5h","window":"5h"}"#,
            r#"{"id":"gemini-5h","window":"5h","remaining_fraction":0.25,"reset_time":"2026-12-02T18:38:47Z"}"#,
        ))
        .unwrap();
        let quota = quotas(&value).quota.unwrap();
        assert_eq!(quota["gemini-5h"].used(), Some(75.0));
        assert_eq!(quota["gemini-5h"].resets_at(0), Some(1_796_236_727_000));
        assert!(quota["3p-5h"].disabled);
    }
}
