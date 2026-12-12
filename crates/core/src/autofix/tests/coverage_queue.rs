use super::{done, item};
use crate::autofix::{Absorbed, Collector, FixSighting, Session};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use crate::observe::{enqueue_runtime, queued};
use crate::rpgmaker::text_key;
use crate::runtime::tests::TestHome;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::time::Instant;

const PAIR: (&str, &str) = ("Japanese", "English");

struct Fixture {
    _home: TestHome,
    game: Game,
    session: Session,
    collector: Collector,
}

impl Fixture {
    fn new(lines: &[&str]) -> Self {
        let home = TestHome::new();
        let path = home.path().join("original");
        fs::create_dir_all(path.join("data")).unwrap();
        fs::create_dir_all(path.join("js")).unwrap();
        fs::write(path.join("js/rmmz_core.js"), "// synthetic").unwrap();
        fs::write(path.join("data/System.json"), "{}").unwrap();
        let list: Vec<_> = lines
            .iter()
            .map(|text| json!({"code": 401, "parameters": [text]}))
            .collect();
        fs::write(
            path.join("data/Map001.json"),
            json!({"events": [null, {"pages": [{"list": list}]}]}).to_string(),
        )
        .unwrap();
        let game = Game::detect(path.to_str().unwrap()).unwrap();
        let mut collector =
            Collector::with_languages(home.path().join("monitor"), PAIR.0, PAIR.1).unwrap();
        collector
            .track_activity(&game, &Settings::default(), PAIR.0, PAIR.1)
            .unwrap();
        collector.start_fixes();
        let session = Session::resume(&game, &home.path().join("copy"), PAIR, true, &mut |_| {});
        collector.seed_scan(&session.scan);
        Self {
            _home: home,
            game,
            session,
            collector,
        }
    }

    fn enqueue(&self, lines: &[&str]) {
        enqueue_runtime(&self.game.path, PAIR.0, PAIR.1, &keys(lines)).unwrap();
    }

    fn queued(&self) -> BTreeSet<String> {
        queued(&self.game.path, PAIR.0, PAIR.1).unwrap()
    }
}

fn keys(lines: &[&str]) -> BTreeSet<String> {
    lines.iter().map(|text| text_key(text)).collect()
}

#[test]
fn resolved_sighting_removes_drawn_and_extracted_queue_keys() {
    let drawn = "色付きの合成試験の項目を表示します。";
    let source = format!(r"\C[2]{drawn}");
    let mut fixture = Fixture::new(&[&source]);
    // An earlier sighting queued the draw. The current monitor can map it
    // back to the formatted source and writes that key as well.
    fixture.enqueue(&[drawn]);
    let snapshot = json!({
        "scene": "Scene_Map",
        "visible": [{"t": drawn, "window": "message", "cls": "Window_Message"}]
    });
    fixture
        .collector
        .record(snapshot.to_string().as_bytes())
        .unwrap();
    assert_eq!(fixture.queued(), keys(&[drawn, &source]));
    fixture.session.take_sightings(
        None,
        fixture.collector.take_fixes(),
        Instant::now(),
        &mut Absorbed::default(),
        &mut |_| {},
    );
    let batch = fixture.session.queue.take_batch();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].text, drawn);
    assert_eq!(batch[0].source.as_deref(), Some(source.as_str()));
    fixture.session.finish_batch(&done(&[drawn], &[])).unwrap();
    assert_eq!(fixture.queued(), keys(&[drawn, &source]));
    fixture.session.game_closed(false);
    assert!(fixture.queued().is_empty());
}

#[test]
fn a_round_resolving_a_plugin_event_also_removes_the_extracted_key() {
    let drawn = "合成テストの凡例を表示します。";
    let source = format!(r"\C[3]{drawn}");
    let mut fixture = Fixture::new(&[&source]);
    fixture.session.game_closed(false);
    let mut cache = TranslationCache::for_game(&fixture.game.path, PAIR.0, PAIR.1).unwrap();
    cache.put_with_meta(
        &source,
        &source,
        json!({"reviewed": true}).as_object().unwrap().clone(),
    );
    cache.flush().unwrap();
    fixture.enqueue(&[drawn, &source]);
    // The plugin event contains the draw only. The round finds its source.
    fixture
        .session
        .queue
        .offer(item(drawn, true), Instant::now());
    let batch = fixture.session.queue.take_batch();
    let result = crate::autofix::run_batch(
        &fixture.game,
        &Settings::default(),
        PAIR,
        &batch,
        &crate::pipeline::Ctl::default(),
        None,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(result.not_needed, [drawn]);
    fixture.session.finish_batch(&result).unwrap();
    fixture.session.end(false, &mut |_| {});
    assert!(queued(&fixture.game.path, PAIR.0, PAIR.1)
        .unwrap()
        .is_empty());
}

#[test]
fn closing_prunes_only_answered_stale_extracted_keys_without_rescanning() {
    let answered = "合成試験の緑の箱には結果が入っています。";
    let reviewed = "合成試験のレビュー欄は空欄です。";
    let missing = "合成試験の赤い箱には何も入っていません。";
    let active = "合成試験の青い箱には用紙が入っています。";
    let abandoned = "合成試験の黒い箱には鉛筆が入っています。";
    let deferred = "合成試験の黄色い箱には封筒が入っています。";
    let lines = [answered, reviewed, missing, active, abandoned, deferred];
    let mut fixture = Fixture::new(&lines);
    let mut cache = TranslationCache::for_game(&fixture.game.path, PAIR.0, PAIR.1).unwrap();
    cache.put(answered, "The green test box contains the results.");
    cache.put_with_meta(
        reviewed,
        reviewed,
        json!({"reviewed": true}).as_object().unwrap().clone(),
    );
    cache.put(active, "The blue test box contains a sheet of paper.");
    cache.put(abandoned, "The black test box contains a pencil.");
    cache.put(deferred, "The yellow test box contains an envelope.");
    cache.flush().unwrap();
    fixture.enqueue(&lines);
    fixture
        .session
        .queue
        .offer(item(abandoned, true), Instant::now());
    fixture.session.record_added(&mut |_| {});
    assert_eq!(fixture.session.queue.take_batch().len(), 1);
    fixture.session.abandon_batch().unwrap();
    fixture
        .session
        .queue
        .offer(item(deferred, true), Instant::now());
    fixture.session.record_added(&mut |_| {});
    assert_eq!(fixture.session.queue.take_batch().len(), 1);
    fixture
        .session
        .finish_batch(&crate::autofix::BatchResult {
            deferred: vec![deferred.to_owned()],
            ..Default::default()
        })
        .unwrap();
    fixture
        .session
        .queue
        .offer(item(active, true), Instant::now());
    fixture.session.record_added(&mut |_| {});
    let saved_scan = fixture.session.scan.current().unwrap();
    fixture.session.game_closed(false);
    assert_eq!(
        fixture.queued(),
        keys(&[missing, active, abandoned, deferred])
    );
    assert!(std::sync::Arc::ptr_eq(
        &saved_scan,
        &fixture.session.scan.current().unwrap()
    ));
    assert_eq!(fixture.session.scan.extractions(), 0);
}

#[test]
fn work_finished_after_close_prunes_covered_number_variants_at_end() {
    let first = "合成試験の残りは1件です。";
    let variant = "合成試験の残りは2件です。";
    let failed = "未処理の合成試験は3件です。";
    let failed_variant = "未処理の合成試験は4件です。";
    let mut fixture = Fixture::new(&[]);
    fixture.enqueue(&[first, variant, failed, failed_variant]);
    let sightings = [first, variant, failed, failed_variant]
        .into_iter()
        .map(|text| FixSighting {
            text: text.to_owned(),
            drawn: None,
            runtime_only: true,
            plugin: None,
            scene: None,
            map: None,
            whence: "Window_Test".into(),
            speaker: None,
        })
        .collect();
    fixture.session.take_sightings(
        None,
        sightings,
        Instant::now(),
        &mut Absorbed::default(),
        &mut |_| {},
    );
    fixture.session.game_closed(false);
    assert_eq!(
        fixture.queued(),
        keys(&[first, variant, failed, failed_variant])
    );
    assert_eq!(fixture.session.queue.take_batch().len(), 2);
    fixture
        .session
        .finish_batch(&done(&[first], &[failed]))
        .unwrap();
    assert_eq!(
        fixture.queued(),
        keys(&[first, variant, failed, failed_variant])
    );
    fixture.session.end(false, &mut |_| {});
    assert_eq!(
        queued(&fixture.game.path, PAIR.0, PAIR.1).unwrap(),
        keys(&[failed, failed_variant])
    );
}

#[test]
fn a_failed_screen_queue_write_warns_and_leaves_the_old_queue() {
    let mut fixture = Fixture::new(&[]);
    let fixed = "Synthetic answered row";
    let pending = "Synthetic pending row";
    let path = crate::game_store::pair_file(
        &fixture.game.path,
        PAIR.0,
        PAIR.1,
        crate::game_store::QUEUE_FILE,
    )
    .unwrap();
    fs::write(
        &path,
        json!({"v": 1, "pending": keys(&[fixed, pending])}).to_string(),
    )
    .unwrap();
    // Force the replacement to fail while the current queue is readable.
    fs::create_dir(path.with_extension("json.lock")).unwrap();
    fixture
        .session
        .queue
        .offer(item(fixed, true), Instant::now());
    fixture.session.record_added(&mut |_| {});
    assert_eq!(fixture.session.queue.take_batch().len(), 1);
    fixture.session.finish_batch(&done(&[fixed], &[])).unwrap();
    fixture
        .session
        .queue
        .offer(item(pending, true), Instant::now());

    let mut log = Vec::new();
    let summary = fixture
        .session
        .end(false, &mut |line| log.push(line.to_owned()));
    assert_eq!((summary.fixed, summary.left), (1, 1));
    assert_eq!(
        queued(&fixture.game.path, PAIR.0, PAIR.1).unwrap(),
        keys(&[fixed, pending])
    );
    assert!(
        log.iter()
            .any(|line| line.contains("could not save the screen queue")),
        "{log:?}"
    );
}
