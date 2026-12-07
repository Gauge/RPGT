use super::*;
use serde_json::json;

fn test_speakers(list: &Value, plugins: &SpeakerPlugins) -> Vec<Option<String>> {
    let mut actors = Portraits::new(json!([
        null,
        {"name":"Vela","nickname":"Star","faceName":"VelaFace","faceIndex":0},
        {"name":"Nira","nickname":"Star","faceName":"NiraFace","faceIndex":0}
    ]));
    let rows = commands(
        list.as_array().unwrap(),
        &actors,
        false,
        true,
        &CommonStaging::default(),
        plugins,
    );
    for row in &rows {
        actors.observe(&row.cues);
    }
    rows.iter()
        .filter(|row| row.code == 401)
        .map(|row| actors.speaker(&row.cues).and_then(|s| s.name))
        .collect()
}

#[test]
fn picture_filenames_need_a_unique_owner_and_no_conflicting_labels() {
    let list = json!([
        {"code":231,"parameters":[1,"portraits/Vela"]},
        {"code":230,"parameters":[2]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Greeting"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["No picture staged for this page"]},
        {"code":231,"parameters":[1,"portrait_Star"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Shared nickname"]},
        {"code":231,"parameters":[1,"Vela"]},
        {"code":231,"parameters":[2,"Nira"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Two possible speakers"]},
        {"code":231,"indent":1,"parameters":[1,"Vela"]},
        {"code":412,"indent":0,"parameters":[]},
        {"code":101,"indent":0,"parameters":["",0,0,0,""]},
        {"code":401,"indent":0,"parameters":["No evidence on the outer path"]},
        {"code":231,"parameters":[1,"Vela"]},
        {"code":235,"parameters":[1]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Erased"]},
        {"code":231,"parameters":[1,"portraits/Vela_other"]},
        {"code":101,"parameters":["",0,0,0,"Nira"]},
        {"code":401,"parameters":["Name box wins"]},
        {"code":231,"parameters":[1,"portraits/Vela_other"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["The known conflict suppresses the filename guess"]},
        {"code":231,"parameters":[1,"portraits/Guide_angry"]},
        {"code":101,"parameters":["",0,0,0,"Guide"]},
        {"code":401,"parameters":["Evidence from a labeled page"]},
        {"code":231,"parameters":[1,"portraits/Guide_angry"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Known picture without a database actor"]}
    ]);
    assert_eq!(
        test_speakers(&list, &SpeakerPlugins::default()),
        [
            Some("Vela".into()),
            None,
            None,
            None,
            None,
            None,
            Some("Nira".into()),
            None,
            Some("Guide".into()),
            Some("Guide".into())
        ]
    );
}

#[test]
fn a_repeated_editor_face_does_not_identify_alternating_speakers() {
    let list = json!([
        {"code":101,"parameters":["VelaFace",0,2,2,""]},
        {"code":401,"parameters":["\\N[1]: First voice"]},
        {"code":401,"parameters":["No inline label here"]},
        {"code":117,"parameters":[2]},
        {"code":101,"parameters":["VelaFace",0,2,2,""]},
        {"code":401,"parameters":["\\PY[55]\\PX[175]Different voice over a staged portrait"]},
        {"code":401,"parameters":["\\N[1] would know about that"]},
        {"code":101,"parameters":["VelaFace",0,2,2,"Nira"]},
        {"code":401,"parameters":["Explicit speaker owns this message"]},
        {"code":401,"parameters":["And its continuation"]},
        {"code":101,"parameters":["VelaFace",0,2,2,""]},
        {"code":401,"parameters":["Another message, same editor face"]}
    ]);
    assert_eq!(
        test_speakers(&list, &SpeakerPlugins::default()),
        [
            Some("Vela".into()),
            None,
            None,
            None,
            Some("Nira".into()),
            Some("Nira".into()),
            None
        ]
    );
}

#[test]
fn face_ownership_checks_other_maps_and_keeps_indices_separate() {
    let root = std::env::temp_dir().join(format!("rpgt-face-ownership-{}", std::process::id()));
    std::fs::create_dir_all(root.join("data")).unwrap();
    let game = Game {
        path: root.clone(),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: "Face ownership fixture".into(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let write = |file, data: Value| {
        std::fs::write(root.join("data").join(file), data.to_string()).unwrap();
    };
    write(
        "Actors.json",
        json!([
            null,
            {"name":"Vela","faceName":"Sheet","faceIndex":0},
            {"name":"Nira","faceName":"Sheet","faceIndex":1},
            {"name":"Ada","faceName":"Crowd","faceIndex":0},
            {"name":"Rae","faceName":"Crowd","faceIndex":0}
        ]),
    );
    let map = |pages: &[(&str, u64, &str)]| {
        let pages: Vec<_> = pages
            .iter()
            .map(|(file, slot, name)| {
                json!({"list":[
                    {"code":101,"parameters":[file,slot,0,2,name]},
                    {"code":401,"parameters":["Dialogue"]}
                ]})
            })
            .collect();
        json!({"events":[null,{"pages":pages}]})
    };
    write(
        "Map001.json",
        map(&[
            ("Sheet", 0, ""),
            ("Sheet", 1, ""),
            ("Visitor", 0, ""),
            ("Crowd", 0, ""),
        ]),
    );
    write(
        "Map002.json",
        map(&[
            ("Sheet", 0, "Vela"),
            ("Sheet", 0, "Nira"),
            ("Visitor", 0, "Guide"),
            ("Crowd", 0, "Ada"),
        ]),
    );
    let mut scenes = SceneIndex::new(&game).unwrap();
    let result: Vec<_> = (0..4)
        .map(|page| {
            let path = [
                Seg::Key("events".into()),
                Seg::Idx(1),
                Seg::Key("pages".into()),
                Seg::Idx(page),
                Seg::Key("list".into()),
                Seg::Idx(1),
                Seg::Key("parameters".into()),
                Seg::Idx(0),
            ];
            scenes
                .classify("Map001.json", &path)
                .unwrap()
                .speaker
                .and_then(|s| s.name)
        })
        .collect();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(
        result,
        [None, Some("Nira".into()), Some("Guide".into()), None]
    );
}

#[test]
fn conditional_common_event_pictures_disqualify_only_the_affected_face() {
    let events = json!([null,
        {"list":[
            {"code":111,"parameters":[1,2,0,0,0]},
            {"code":231,"indent":1,"parameters":[1,"First",0,0]},
            {"code":411,"parameters":[]},
            {"code":231,"indent":1,"parameters":[1,"Second",0,0]},
            {"code":412,"parameters":[]}
        ]},
        {"list":[{"code":117,"parameters":[1]}]},
        {"list":[{"code":231,"parameters":[2,"Bubble",0,1]}]},
        {"list":[{"code":235,"parameters":[1]}]}
    ]);
    let list = json!([
        {"code":101,"parameters":["VelaFace",0,2,2,""]},
        {"code":401,"parameters":["Message without a new picture call"]},
        {"code":117,"parameters":[2]},
        {"code":117,"parameters":[3]},
        {"code":101,"parameters":["VelaFace",0,2,2,""]},
        {"code":401,"parameters":["\\PX[175]Message with a staged portrait and bubble"]},
        {"code":117,"parameters":[2]},
        {"code":231,"parameters":[1,"Scenery",0,1]},
        {"code":101,"parameters":["NiraFace",0,2,2,""]},
        {"code":401,"parameters":["The ordinary face survives variable-controlled scenery"]},
        {"code":231,"parameters":[1,"Vela",0,0]},
        {"code":117,"parameters":[4]},
        {"code":101,"parameters":["",0,2,2,""]},
        {"code":401,"parameters":["A called event erased the staged portrait"]}
    ]);
    let mut portraits = Portraits::new(json!([
        null, {"name":"Vela","faceName":"VelaFace","faceIndex":0},
        {"name":"Nira","faceName":"NiraFace","faceIndex":0}
    ]));
    let common = CommonStaging::new(&events, &portraits);
    assert_eq!(common.dynamic, HashSet::from([1, 2, 3]));
    let rows = commands(
        list.as_array().unwrap(),
        &portraits,
        false,
        true,
        &common,
        &SpeakerPlugins::default(),
    );
    for row in &rows {
        portraits.observe(&row.cues);
    }
    assert!(portraits.speaker(&rows[1].cues).is_none());
    assert!(portraits.speaker(&rows[5].cues).is_none());
    assert_eq!(
        portraits
            .speaker(&rows[9].cues)
            .and_then(|s| s.name)
            .as_deref(),
        Some("Nira")
    );
    assert!(portraits.speaker(&rows[13].cues).is_none());
}

#[test]
fn bare_actor_references_need_corroboration_and_stay_on_their_own_line() {
    let list = json!([
        {"code":101,"parameters":["",0,0,2,"Vela"]},
        {"code":401,"parameters":["\\N[1] reporting in."]},
        {"code":101,"parameters":["",0,0,2,"Vela"]},
        {"code":401,"parameters":["\\N[2] sent me."]},
        {"code":101,"parameters":["",0,0,2,""]},
        {"code":401,"parameters":["\\N[1] checking in."]},
        {"code":401,"parameters":["No label on this line."]},
        {"code":401,"parameters":["\\N[2] will be here later."]}
    ]);
    assert_eq!(
        test_speakers(&list, &SpeakerPlugins::default()),
        [
            Some("Vela".into()),
            Some("Vela".into()),
            Some("Vela".into()),
            None,
            None
        ]
    );
}

#[test]
fn only_active_yep_name_boxes_set_the_speaker_for_the_entire_message() {
    let list = json!([
        {"code":101,"parameters":["UnmappedFace",0,0,2,""]},
        {"code":401,"parameters":["First line"]},
        {"code":401,"parameters":["\\NR<\\OC[3]Nira>Second line \\n<Vela>"]},
        {"code":101,"parameters":["",0,0,2,""]},
        {"code":401,"parameters":["\\N3<\\C[0]\\N[1]>Actor lookup"]},
        {"code":101,"parameters":["",0,0,2,""]},
        {"code":401,"parameters":["\\n<\\V[1]>Runtime name"]}
    ]);
    assert_eq!(
        test_speakers(&list, &SpeakerPlugins::default()),
        [None, None, None, None]
    );
    let plugins = SpeakerPlugins {
        name_boxes: true,
        ..SpeakerPlugins::default()
    };
    assert_eq!(
        test_speakers(&list, &plugins),
        [
            Some("Nira".into()),
            Some("Nira".into()),
            Some("Vela".into()),
            None
        ]
    );
}

#[test]
fn plugin_speaker_roles_apply_to_typed_commands_and_literal_script_dispatch() {
    let plugin = plugins_meta::Plugin::fixture(
        r#"
            /*:
             * @command Name
             * @arg speakerName
             * @type string
             * @arg actorId
             * @type actor
             * @command Actor
             * @arg speaker
             * @type actor
             * @command Face
             * @arg speakerFace
             * @type file
             * @dir img/faces/
             * @arg speakerFaceIndex
             * @type number
             */
        "#,
    );
    let plugins = SpeakerPlugins {
        commands: vec![(plugin.name, plugin.meta.commands)],
        dispatch: plugins_meta::Dispatch {
            positional: true,
            named: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let list = json!([
        {"code":357,"parameters":["Fixture","Name","",{"speakerName":"Vela","actorId":"2"}]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["The target actor is not the speaker"]},
        {"code":356,"parameters":["Actor 2"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Legacy dispatcher"]},
        {"code":355,"parameters":["PluginManager.callCommand(this, 'Fixture', 'Face', {speakerFace:'VelaFace', speakerFaceIndex:0});"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Literal script with face"]},
        {"code":355,"parameters":["this.pluginCommand('Actor', [$gameVariables.value(1)]);"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Dynamic script"]},
        {"code":355,"parameters":["this.pluginCommand('Actor', ['2']);"]},
        {"code":655,"parameters":["this.changeSpeaker();"]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Unanalysed continuation"]}
    ]);
    assert_eq!(
        test_speakers(&list, &plugins),
        [
            Some("Vela".into()),
            Some("Nira".into()),
            Some("Vela".into()),
            None,
            None
        ]
    );
}

#[test]
fn conditional_plugin_override_does_not_prove_a_portrait_mapping() {
    for guard in ["if (false)", "false &&"] {
        let plugin = plugins_meta::Plugin::fixture(&format!(
            "{guard} Game_Message.prototype.faceName = function() {{
                    return $gameSwitches.value(7) ? 'VelaFace' : 'NiraFace';
                }};"
        ));
        assert_eq!(plugin.portrait_getter(), Some(None));
    }
}

#[test]
fn staged_variable_needs_a_proven_draw_path_and_a_literal_assignment() {
    let plugin = plugins_meta::Plugin::fixture(
        r#"
            Game_Message.prototype.faceName = function() {
                return $gameVariables.value(7) === 2 ? 'VelaFace' : 'NiraFace';
            };
        "#,
    );
    let plugins = SpeakerPlugins {
        portrait: plugin.portrait_getter().unwrap(),
        ..Default::default()
    };
    let list = json!([
        {"code":122,"parameters":[7,7,0,0,2]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Selected face"]},
        {"code":122,"parameters":[7,7,0,0,3]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Different selection"]},
        {"code":122,"parameters":[7,7,0,0,2]},
        {"code":122,"parameters":[7,7,1,0,2]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Relative update"]}
    ]);
    assert_eq!(
        test_speakers(&list, &plugins),
        [Some("Vela".into()), Some("Nira".into()), None]
    );
    assert_eq!(
        test_speakers(&list, &SpeakerPlugins::default()),
        [None, None, None]
    );
    let switch = plugins_meta::Plugin::fixture(
        r#"
            Game_Message.prototype.faceName = function() {
                return $gameSwitches.value(7) ? 'VelaFace' : 'NiraFace';
            };
        "#,
    );
    let plugins = SpeakerPlugins {
        portrait: switch.portrait_getter().unwrap(),
        ..Default::default()
    };
    let list = json!([
        {"code":121,"parameters":[7,7,1]},
        {"code":101,"parameters":["",0,0,0,""]},
        {"code":401,"parameters":["Switch is off"]}
    ]);
    assert_eq!(test_speakers(&list, &plugins), [Some("Nira".into())]);
}

#[test]
fn conversation_and_nested_choice_boundaries_follow_commands() {
    let list = json!([
        {"code":101,"indent":0,"parameters":["Face",1,0,0,"\\N[1]"]},
        {"code":401,"indent":0,"parameters":["First line"]},
        {"code":102,"indent":0,"parameters":[["Open","Wait"]]},
        {"code":402,"indent":0,"parameters":[0,"Open"]},
        {"code":101,"indent":1,"parameters":["",0,0,0,""]},
        {"code":401,"indent":1,"parameters":["\\N[1]: Second line"]},
        {"code":402,"indent":0,"parameters":[1,"Wait"]},
        {"code":401,"indent":1,"parameters":["Third line"]},
        {"code":404,"indent":0,"parameters":[]},
        {"code":101,"indent":0,"parameters":["",0,0,0,""]},
        {"code":401,"indent":0,"parameters":["After the choice"]}
    ]);
    let portraits = Portraits::new(json!([null,{"name":"Vela"}]));
    let info = commands(
        list.as_array().unwrap(),
        &portraits,
        false,
        true,
        &CommonStaging::default(),
        &SpeakerPlugins::default(),
    );
    assert_eq!(info[0].group, info[2].group);
    assert_eq!(
        portraits.speaker(&info[1].cues).unwrap().name.as_deref(),
        Some("Vela")
    );
    assert_eq!(
        portraits.speaker(&info[1].cues).unwrap().face,
        Some(("Face".into(), 1))
    );
    assert_eq!(portraits.speaker(&info[5].cues).unwrap().actor_id, Some(1));
    assert_eq!(info[5].branches, ["Open"]);
    assert_eq!(info[7].branches, ["Wait"]);
    assert_ne!(info[5].group, info[7].group);
    assert!(info[10].branches.is_empty());
    assert_ne!(info[10].group, info[7].group);
}
#[test]
fn picture_only_common_events_connect_messages_without_leaking_a_speaker() {
    let events = json!([null,
        {"list":[{"code":231,"parameters":[1,"Portrait"]}]},
        {"list":[{"code":117,"parameters":[1]}]},
        {"list":[{"code":101,"parameters":[]}]},
        {"list":[{"code":117,"parameters":[4]}]},
        {"list":[{"code":122,"parameters":[1,1,0,4,"sideEffect()"]}]}
    ]);
    let bridges = CommonStaging::new(&events, &Portraits::new(Value::Null));
    assert_eq!(bridges.presentation, HashSet::from([1, 2]));

    let list = json!([
        {"code":101,"indent":0,"parameters":["",0,0,0,"Vela"]},
        {"code":401,"indent":0,"parameters":["Before the portrait"]},
        {"code":122,"indent":0,"parameters":[1,1,0,0,2]},
        {"code":117,"indent":0,"parameters":[2]},
        {"code":101,"indent":0,"parameters":["",0,0,0,""]},
        {"code":401,"indent":0,"parameters":["After the portrait"]},
        {"code":117,"indent":0,"parameters":[3]},
        {"code":101,"indent":0,"parameters":["",0,0,0,"Silas"]},
        {"code":401,"indent":0,"parameters":["After the other conversation"]}
    ]);
    let staged = commands(
        list.as_array().unwrap(),
        &Portraits::new(Value::Null),
        false,
        true,
        &bridges,
        &SpeakerPlugins::default(),
    );
    assert_eq!(staged[1].group, staged[5].group);
    assert!(Portraits::new(Value::Null)
        .speaker(&staged[5].cues)
        .is_none());
    assert_ne!(staged[5].group, staged[8].group);
}
