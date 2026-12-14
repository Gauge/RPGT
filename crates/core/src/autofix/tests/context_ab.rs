//! By hand: does telling the model where an on-screen line was drawn help?
//!
//! About 60 synthetic Japanese lines are built here from templates (half
//! short labels, half log, help and list lines), translated in batches with
//! and without the "Shown in" line, and checked by the pipeline's own
//! checker. Each line's register is then judged: a label should stay a
//! short label, a log or help line should read as a sentence.
//!
//! RPGMRT_AB_BASE: a llama-server serving the model, e.g. http://127.0.0.1:8090
//! RPGMRT_AB_PROFILE: its prompt profile (default index-translate-9b)
//! RPGMRT_AB_RUNS: repetitions of each arm (default 2)
//! RPGMRT_AB_OUT: optional file for the per-line answers

use crate::llm::{Llm, ScenePrompt};
use crate::pipeline::{check_batch_answer, CheckedAnswer};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Register {
    Label,
    Sentence,
    ListRow,
}

struct Line {
    text: String,
    shown: &'static str,
    register: Register,
}

fn lines() -> Vec<Line> {
    let mut out = Vec::new();
    let mut push = |text: String, shown, register| {
        out.push(Line {
            text,
            shown,
            register,
        })
    };
    for command in [
        "アイテム",
        "スキル",
        "装備",
        "ステータス",
        "並び替え",
        "セーブ",
        "オプション",
        "ゲーム終了",
        "購入する",
        "売却する",
        "やめる",
        "捨てる",
        "使う",
        "調べる",
        "逃げる",
    ] {
        push(command.into(), "menu item (Scene_Menu)", Register::Label);
    }
    for label in [
        "体力",
        "魔力",
        "攻撃力",
        "防御力",
        "素早さ",
        "経験値",
        "所持金",
        "次のレベルまで",
    ] {
        push(label.into(), "label (Scene_Status)", Register::Label);
    }
    for state in ["毒", "麻痺", "睡眠", "混乱", "戦闘不能", "沈黙", "暗闇"] {
        push(state.into(), "label (Scene_Battle)", Register::Label);
    }
    let actors = ["リナ", "カイト", "ミオ"];
    let enemies = ["スライム", "ゴブリン", "コウモリ"];
    let items = ["ポーション", "エーテル", "毒消し草"];
    let skills = ["ファイア", "ヒール", "サンダー"];
    let battle = [
        "{a}の攻撃！",
        "{e}に{n}のダメージを与えた！",
        "{a}は{n}のダメージを受けた！",
        "{e}を倒した！",
        "{a}は{s}を唱えた！",
        "{e}は毒にかかった！",
        "{a}のHPが{n}回復した！",
        "経験値{n}を獲得！",
        "{n}Gを手に入れた！",
        "{a}はレベル{n}に上がった！",
        "{e}の反撃！",
        "{a}は身を守っている。",
        "{e}たちが現れた！",
        "{a}は眠ってしまった！",
        "{e}は逃げ出した！",
        "{a}は{i}を使った！",
    ];
    let help = [
        "{i}：体力を{n}回復する。",
        "敵一体に炎属性のダメージを与える。",
        "装備すると防御力が{n}上がる。",
        "状態異常を一つ治す。",
        "戦闘中は使用できない。",
        "味方全体の魔力を少し回復する。",
        "一定確率で敵を眠らせる。",
    ];
    let list = [
        "{i} ×{n}",
        "{s}　消費MP {n}",
        "{i}　所持数 {n}",
        "{s}を覚えた",
        "{i}を買う",
        "{i}　{n}G",
        "{e}の巣",
    ];
    let fill = |template: &str, k: usize| {
        template
            .replace("{a}", actors[k % 3])
            .replace("{e}", enemies[(k + 1) % 3])
            .replace("{i}", items[(k + 2) % 3])
            .replace("{s}", skills[k % 3])
            .replace("{n}", &(7 + 13 * k).to_string())
    };
    for (k, template) in battle.iter().enumerate() {
        push(
            fill(template, k),
            "battle log (Scene_Battle)",
            Register::Sentence,
        );
    }
    for (k, template) in help.iter().enumerate() {
        push(
            fill(template, k),
            "help text (Scene_Item)",
            Register::Sentence,
        );
    }
    for (k, template) in list.iter().enumerate() {
        push(
            fill(template, k),
            "menu item (Scene_Item)",
            Register::ListRow,
        );
    }
    // A fixed interleave, so a batch holds lines from several windows, as
    // an Auto fix batch of recent sightings does.
    let mut mixed = Vec::new();
    let half = out.len() / 2;
    let (labels, rest) = out.split_at(half);
    for k in 0..half.max(rest.len()) {
        if let Some(line) = rest.get(k) {
            mixed.push(Line {
                text: line.text.clone(),
                ..*line
            });
        }
        if let Some(line) = labels.get(k) {
            mixed.push(Line {
                text: line.text.clone(),
                ..*line
            });
        }
    }
    mixed
}

/// Does the answer read as its window's register?
fn register_fits(register: Register, answer: &str) -> bool {
    let answer = answer.trim();
    let words = answer.split_whitespace().count();
    let ends = answer.ends_with(['.', '!', '?', '。', '！']);
    match register {
        Register::Label => words <= 4 && !ends,
        Register::Sentence => words >= 2 && ends,
        Register::ListRow => words <= 6 && !answer.ends_with('.'),
    }
}

#[derive(Default, Debug)]
struct Tally {
    lines: usize,
    accepted: usize,
    failed: usize,
    register: BTreeMap<String, (usize, usize)>,
    seconds: f64,
}

#[test]
#[ignore = "needs a model endpoint; run by hand"]
fn display_context_ab() {
    let base = std::env::var("RPGMRT_AB_BASE").expect("RPGMRT_AB_BASE");
    let profile_id =
        std::env::var("RPGMRT_AB_PROFILE").unwrap_or_else(|_| "index-translate-9b".into());
    let runs: usize = std::env::var("RPGMRT_AB_RUNS")
        .ok()
        .and_then(|runs| runs.parse().ok())
        .unwrap_or(2);
    let profile = crate::runtime::prompt_profile(&profile_id).unwrap();
    let cfg = crate::config::defaults();
    let llm = Llm::with_prompt_profile(&cfg, &base, &profile_id, profile, &mut |_| {}).unwrap();
    let lines = lines();
    assert!(lines.len() >= 60, "{} lines", lines.len());
    let mut report = String::new();
    let mut tallies: BTreeMap<(&str, usize), Tally> = BTreeMap::new();
    for run in 0..runs {
        // Alternate the order of the arms between runs.
        let arms = if run % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        };
        for with_context in arms {
            let arm = if with_context { "context" } else { "none" };
            let tally = tallies.entry((arm, run)).or_default();
            let started = std::time::Instant::now();
            for chunk in lines.chunks(profile.batch_strings) {
                let texts: Vec<String> = chunk.iter().map(|line| line.text.clone()).collect();
                let prepared: Vec<_> = texts.iter().map(|text| llm.prepare_line(text)).collect();
                let masked: Vec<String> = prepared.iter().map(|line| line.masked.clone()).collect();
                let shown: Vec<Option<String>> = chunk
                    .iter()
                    .map(|line| with_context.then(|| line.shown.to_owned()))
                    .collect();
                let speakers = vec![None; chunk.len()];
                let others = crate::codes::BatchLiterals::new(&texts);
                let replies = llm.translate_scene(
                    &masked,
                    "Japanese",
                    "English",
                    None,
                    &[],
                    &[],
                    ScenePrompt {
                        speakers: &speakers,
                        characters: &[],
                        shown: &shown,
                        exchanges: &[],
                    },
                    0,
                );
                for (i, line) in chunk.iter().enumerate() {
                    tally.lines += 1;
                    let reply = replies
                        .as_ref()
                        .ok()
                        .and_then(|replies| replies.get(i))
                        .and_then(|reply| reply.as_ref().ok())
                        .and_then(Option::as_deref);
                    let (checked, _) = check_batch_answer(
                        &llm,
                        &prepared[i],
                        reply,
                        Some((&others, i)),
                        "Japanese",
                        "English",
                        "",
                    );
                    let answer = match checked {
                        CheckedAnswer::Translated(text) => {
                            tally.accepted += 1;
                            Some(text)
                        }
                        _ => {
                            tally.failed += 1;
                            None
                        }
                    };
                    let entry = tally
                        .register
                        .entry(format!("{:?}", line.register))
                        .or_default();
                    entry.1 += 1;
                    if answer
                        .as_deref()
                        .is_some_and(|answer| register_fits(line.register, answer))
                    {
                        entry.0 += 1;
                    }
                    report.push_str(&format!(
                        "{run}\t{arm}\t{:?}\t{}\t{}\n",
                        line.register,
                        line.text,
                        answer.as_deref().unwrap_or("<failed>")
                    ));
                }
            }
            tally.seconds = started.elapsed().as_secs_f64();
        }
    }
    for ((arm, run), tally) in &tallies {
        println!(
            "{profile_id} run {run} {arm}: lines {} accepted {} failed {} register {:?} {:.1}s",
            tally.lines, tally.accepted, tally.failed, tally.register, tally.seconds
        );
    }
    if let Ok(out) = std::env::var("RPGMRT_AB_OUT") {
        std::fs::write(out, report).unwrap();
    }
}
