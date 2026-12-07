//! Synthetic unit tests for Unity asset scanning and string extraction.
//!
//! Exercises `read_game`, locale grouping, serialized asset parsing, and safety
//! limits on constructed binary fixtures.
//! Docs: `crates/unity/src/assets/README.md`.

use std::fs;
use std::io::Write;

use super::{read_game, IssueKind, Options, Source};

fn options(source_locale: Option<&str>) -> Options<'_> {
    Options {
        source_locale,
        locale_key: None,
        is_translatable: &|text| text.chars().any(char::is_alphabetic),
    }
}

fn pad(bytes: &mut Vec<u8>, size: usize) {
    bytes.resize(bytes.len().next_multiple_of(size), 0);
}

fn s(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend((text.len() as u32).to_le_bytes());
    bytes.extend(text.as_bytes());
    pad(bytes, 4);
}

fn asset(name: &str, data: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    s(&mut bytes, name);
    s(&mut bytes, data);
    bytes
}

fn mono_script(namespace: &str, name: &str, assembly: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    s(&mut bytes, name);
    bytes.extend([0; 20]); // execution order and properties hash
    s(&mut bytes, name);
    s(&mut bytes, namespace);
    s(&mut bytes, assembly);
    bytes
}

fn mono_behaviour(script_path_id: i64, file_id: i32, fields: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 12]; // null m_GameObject
    bytes.extend([1, 0, 0, 0]); // m_Enabled
    bytes.extend(file_id.to_le_bytes());
    bytes.extend(script_path_id.to_le_bytes());
    s(&mut bytes, "Object name");
    bytes.extend(fields);
    bytes
}

struct TreeNode(&'static str, &'static str, u8, i32, bool);

fn blob(nodes: &[TreeNode], version: u32) -> Vec<u8> {
    let mut strings = Vec::new();
    let mut body = Vec::new();
    for (index, TreeNode(ty, name, level, size, align)) in nodes.iter().enumerate() {
        body.extend(1_u16.to_le_bytes());
        body.extend([*level, 0]);
        for string in [ty, name] {
            body.extend((strings.len() as u32).to_le_bytes());
            strings.extend(string.as_bytes());
            strings.push(0);
        }
        body.extend(size.to_le_bytes());
        body.extend((index as u32).to_le_bytes());
        body.extend((if *align { 0x4000_u32 } else { 0 }).to_le_bytes());
        if version >= 19 {
            body.extend([0; 8]);
        }
    }
    let mut result = Vec::new();
    result.extend((nodes.len() as u32).to_le_bytes());
    result.extend((strings.len() as u32).to_le_bytes());
    result.extend(body);
    result.extend(strings);
    result
}

fn serialized(
    version: u32,
    unity: &str,
    classes: &[(u32, &[TreeNode])],
    objects: &[(i64, u32, Vec<u8>)],
    external: Option<&str>,
) -> Vec<u8> {
    let has_trees = classes.iter().any(|(_, tree)| !tree.is_empty());
    let mut metadata = unity.as_bytes().to_vec();
    metadata.push(0);
    metadata.extend(19_u32.to_le_bytes()); // standalone Windows
    metadata.push(u8::from(has_trees));
    metadata.extend((classes.len() as u32).to_le_bytes());
    for (class, tree) in classes {
        metadata.extend(class.to_le_bytes());
        metadata.push(0); // is stripped
        metadata.extend((-1_i16).to_le_bytes());
        if *class == 114 {
            metadata.extend([0; 16]);
        }
        metadata.extend([0; 16]);
        if has_trees {
            metadata.extend(blob(tree, version));
            if version >= 21 {
                metadata.extend(0_u32.to_le_bytes());
            }
        }
    }
    let mut data = Vec::new();
    metadata.extend((objects.len() as u32).to_le_bytes());
    for (id, ty, bytes) in objects {
        pad(&mut metadata, 4);
        pad(&mut data, 4);
        metadata.extend(id.to_le_bytes());
        if version >= 22 {
            metadata.extend((data.len() as u64).to_le_bytes());
        } else {
            metadata.extend((data.len() as u32).to_le_bytes());
        }
        metadata.extend((bytes.len() as u32).to_le_bytes());
        metadata.extend(ty.to_le_bytes());
        data.extend(bytes);
    }
    metadata.extend(0_u32.to_le_bytes()); // script type references
    metadata.extend(u32::from(external.is_some()).to_le_bytes());
    if let Some(path) = external {
        metadata.extend([0; 21]); // empty prefix, GUID, and type
        metadata.extend(path.as_bytes());
        metadata.push(0);
    }
    if version >= 20 {
        metadata.extend(0_u32.to_le_bytes()); // reference types
    }
    metadata.push(0); // user information
    let header_size = if version >= 22 { 48 } else { 20 };
    let data_offset = (header_size + metadata.len()).next_multiple_of(16);
    let total = data_offset + data.len();
    let mut output = Vec::new();
    if version >= 22 {
        output.extend([0; 8]);
        output.extend(version.to_be_bytes());
        output.extend([0; 8]); // legacy offset and endian bytes
        output.extend((metadata.len() as u32).to_be_bytes());
        output.extend((total as u64).to_be_bytes());
        output.extend((data_offset as u64).to_be_bytes());
        output.extend([0; 8]);
    } else {
        output.extend((metadata.len() as u32).to_be_bytes());
        output.extend((total as u32).to_be_bytes());
        output.extend(version.to_be_bytes());
        output.extend((data_offset as u32).to_be_bytes());
        output.extend([0; 4]);
    }
    output.extend(metadata);
    output.resize(data_offset, 0);
    output.extend(data);
    output
}

fn compressed(kind: u16, bytes: &[u8]) -> Vec<u8> {
    if kind == 2 {
        return lz4_flex::block::compress(bytes);
    }
    let mut encoded = Vec::new();
    let options = lzma_rust2::LzmaOptions::with_preset(1);
    let mut writer =
        lzma_rust2::LzmaWriter::new_use_header(&mut encoded, &options, Some(bytes.len() as u64))
            .unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap();
    encoded.drain(5..13);
    encoded
}

fn bundle(data: &[u8], compression: u16, at_end: bool, hostile: bool) -> Vec<u8> {
    let chunks: Vec<_> = data
        .chunks(64)
        .map(|raw| (raw.len(), compressed(compression, raw)))
        .collect();
    let mut table = vec![0; 16];
    table.extend((chunks.len() as u32).to_be_bytes());
    for (len, block) in &chunks {
        table.extend((if hostile { u32::MAX } else { *len as u32 }).to_be_bytes());
        table.extend((block.len() as u32).to_be_bytes());
        table.extend(compression.to_be_bytes());
    }
    table.extend(1_u32.to_be_bytes());
    table.extend(0_u64.to_be_bytes());
    table.extend((data.len() as u64).to_be_bytes());
    table.extend(4_u32.to_be_bytes()); // serialized file
    table.extend(b"inner.assets\0");
    let directory = compressed(2, &table);
    let mut bytes = b"UnityFS\0".to_vec();
    bytes.extend(7_u32.to_be_bytes());
    bytes.extend(b"5.x.x\x006000.0.1f1\0");
    let size_pos = bytes.len();
    bytes.extend([0; 8]);
    bytes.extend((directory.len() as u32).to_be_bytes());
    bytes.extend((table.len() as u32).to_be_bytes());
    bytes.extend((0x42_u32 | if at_end { 0x80 } else { 0 }).to_be_bytes());
    pad(&mut bytes, 16);
    if !at_end {
        bytes.extend(&directory);
    }
    for (_, block) in chunks {
        bytes.extend(block);
    }
    if at_end {
        bytes.extend(directory);
    }
    let len = bytes.len() as u64;
    bytes[size_pos..size_pos + 8].copy_from_slice(&len.to_be_bytes());
    bytes
}

#[test]
fn streams_loose_and_bundled_assets_and_reports_failures_independently() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("Example_Data");
    let streaming = data.join("StreamingAssets/nested");
    fs::create_dir_all(&streaming).unwrap();
    let loose = serialized(
        17,
        "2019.4.8f1",
        &[(49, &[])],
        &[(1, 0, asset("sample.txt", "Good morning.\n"))],
        None,
    );
    let packed = serialized(
        22,
        "6000.0.1f1",
        &[(49, &[])],
        &[(
            2,
            0,
            asset(
                "sample.json",
                r#"{"key":"IGNORE_ME","ja":"朝ですよ。","fr":"Good morning."}"#,
            ),
        )],
        None,
    );
    fs::write(data.join("level_custom"), &loose).unwrap();
    fs::write(data.join("data.unity3d"), bundle(&packed, 2, false, false)).unwrap();
    fs::write(
        streaming.join("without-extension"),
        bundle(&packed, 1, true, false),
    )
    .unwrap();
    fs::write(
        streaming.join("hostile.bundle"),
        bundle(&packed, 1, false, true),
    )
    .unwrap();
    fs::write(data.join("broken.assets"), &loose[..12]).unwrap();
    let scan = read_game(root, options(Some("fr")));
    assert_eq!(scan.serialized_files, 3);
    assert_eq!(scan.lines.len(), 1);
    assert_eq!(scan.lines[0].text, "Good morning.");
    assert_eq!(scan.lines[0].origins.len(), 3);
    assert!(scan.lines[0]
        .origins
        .iter()
        .any(|origin| origin.file.entry.as_deref() == Some("inner.assets")));
    assert_eq!(scan.issues.len(), 2);
    assert!(scan
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::Limit)));
    assert!(scan
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::InvalidData)));
    assert_eq!(fs::read(data.join("level_custom")).unwrap(), loose);
}

#[test]
fn bracketed_story_text_has_clean_lookups_and_its_own_priority() {
    let folder = tempfile::tempdir().unwrap();
    let plain = (0..2100)
        .map(|index| format!("This is unstructured document number {index}.\n"))
        .collect::<String>();
    let story = concat!(
        "[scene id=BEFORE]\n",
        "; A comment is not dialogue.\n",
        "*chapter_main\n",
        "unused_file.txt\n",
        "UNUSED_TRACK\n",
        "[jump *secret_route]\n",
        "A lantern is lit.[pause][next]\n",
        "[voice source=\"room]night.ogg\" time=8]Bring the key.[pause][next]\n",
        "Listen carefully.[br]\n",
        "You can hear water.[pause][next]\n",
        "Keep the door open.\n",
        "[r]\n",
        "There is fresh air.[pause][next]\n",
        "A guest[actor_name] is on the porch.[pause][next]\n",
        "A note appears.[br]Read it slowly.[pause][next]\n",
        "Hello\n",
        "[iscript]\n",
        "var secretIdentifier = \"Invisible script string\"\n",
        "[endscript]\n",
    );
    fs::write(
        folder.path().join("resources.assets"),
        serialized(
            17,
            "2022.3.62f2",
            &[(49, &[])],
            &[
                (1, 0, asset("catalog.txt", &plain)),
                (2, 0, asset("narrative.txt", story)),
                (
                    3,
                    0,
                    asset("note.txt", "A note [aside] remains in the sentence."),
                ),
                (4, 0, asset("short.txt", "Here is a short scene.[l][r]")),
            ],
            None,
        ),
    )
    .unwrap();
    let report = read_game(folder.path(), options(None));
    let selected: Vec<_> = report.pretranslation_lines().collect();
    let story: Vec<_> = selected
        .iter()
        .filter(|line| {
            line.origins
                .iter()
                .any(|item| item.source == Source::TextAssetScript)
        })
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(
        story,
        [
            "A lantern is lit.",
            "Bring the key.",
            "Listen carefully.\nYou can hear water.",
            "Keep the door open.\nThere is fresh air.",
            "A guest",
            "is on the porch.",
            "A note appears.\nRead it slowly.",
            "Hello",
            "Here is a short scene.",
        ]
    );
    assert_eq!(selected.first().unwrap().text, "A lantern is lit.");
    assert_eq!(selected.len(), 2101 + story.len());
    assert!(report
        .lines
        .iter()
        .any(|line| line.text == "A note [aside] remains in the sentence."));
}

#[test]
fn text_asset_json_recovers_dialogue_next_to_a_bare_nan_value() {
    let temp = tempfile::tempdir().unwrap();
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[
            (
                1,
                0,
                asset(
                    "story",
                    r#"{"text":"The notice says \"NaN\".", "delay": NaN, "cue": [NaN, "Open the window."]}"#,
                ),
            ),
            (
                2,
                0,
                asset(
                    "invalid.json",
                    r#"{"text":"Do not read this.", "delay": NaNmore}"#,
                ),
            ),
            (
                3,
                0,
                asset(
                    "bad-key.json",
                    r#"{"text":"Do not read this either.", NaN: 42}"#,
                ),
            ),
        ],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(
        report
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["The notice says \"NaN\".", "Open the window."],
    );
    assert_eq!(
        report
            .issues
            .values()
            .map(|kinds| kinds
                .get(&IssueKind::InvalidData)
                .copied()
                .unwrap_or_default())
            .sum::<usize>(),
        2
    );
}

#[test]
fn text_asset_formats_pick_the_source_column_and_skip_code_and_keys() {
    let temp = tempfile::tempdir().unwrap();
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[
            (
                1,
                0,
                asset(
                    "dialogue",
                    "Key,French,Arabic\nstr_door,\"Ouvrez, vite !\",افتح الباب.\n",
                ),
            ),
            (
                2,
                0,
                asset("other", "Shader \"Example\"\nDo not take this line."),
            ),
            (
                3,
                0,
                asset(
                    "text.json",
                    r#"[{"locale":"fr","text":"Fermez la porte."},{"locale":"ar","text":"أغلق الباب."}]"#,
                ),
            ),
            (4, 0, asset("bad.json", r#"{"broken":"No ending."#)),
        ],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let aliases = |label: &str| match label {
        "French" | "fr" => Some("fr".into()),
        "Arabic" | "ar" => Some("ar".into()),
        _ => None,
    };
    let mut selected = options(Some("fr"));
    selected.locale_key = Some(&aliases);
    let report = read_game(temp.path(), selected);
    assert_eq!(
        report
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Ouvrez, vite !", "Fermez la porte."]
    );
    assert_eq!(report.lines[0].origins[0].source, Source::TextAssetLocale);
    selected.source_locale = None;
    let unknown = read_game(temp.path(), selected);
    assert!(unknown.lines.is_empty());
    assert!(unknown
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::SourceLocaleUnavailable)));
}

#[test]
fn embedded_tree_reads_display_fields_using_an_external_script_reference() {
    let temp = tempfile::tempdir().unwrap();
    let script = serialized(
        22,
        "6000.0.1f1",
        &[(115, &[])],
        &[(
            17,
            0,
            mono_script("UnityEngine.UI", "Text", "UnityEngine.UI.dll"),
        )],
        None,
    );
    fs::write(temp.path().join("globalgamemanagers.assets"), script).unwrap();
    let tree = [
        TreeNode("MonoBehaviour", "Base", 0, -1, false),
        TreeNode("PPtr<GameObject>", "m_GameObject", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("UInt8", "m_Enabled", 1, 1, true),
        TreeNode("PPtr<MonoScript>", "m_Script", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("string", "m_Name", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
        TreeNode("string", "m_Text", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
    ];
    let mut fields = Vec::new();
    s(&mut fields, "Bonjour, voyageur.");
    let scene = serialized(
        22,
        "6000.0.1f1",
        &[(114, &tree)],
        &[(1, 0, mono_behaviour(17, 1, &fields))],
        Some("archive:/synthetic/globalgamemanagers.assets"),
    );
    fs::write(temp.path().join("level0"), scene).unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(report.lines.len(), 1, "{:?}", report.issues);
    assert_eq!(report.lines[0].text, "Bonjour, voyageur.");
    assert_eq!(report.lines[0].origins[0].source, Source::Ugui);
    assert_eq!(report.display[&Source::Ugui].decoded, 1);
}

#[test]
fn source_locale_filters_unity_and_i2_tables() {
    use super::format::type_tree::{TypeField, TypeValue};
    use super::strings::ObjectText;
    use super::{FileLocation, Report, Scan, OUTPUT_BYTES_BY_TIER};
    use std::sync::Arc;
    let object = |fields: Vec<(&str, TypeValue)>| {
        TypeValue::Object(
            fields
                .into_iter()
                .map(|(name, value)| TypeField {
                    name: name.into(),
                    value,
                })
                .collect(),
        )
    };
    let string = |text: &str| TypeValue::String(text.to_owned());
    let array = TypeValue::Array;
    let table = |tag, line| {
        object(vec![
            ("m_LocaleId", object(vec![("m_Code", string(tag))])),
            (
                "m_TableData",
                array(vec![object(vec![("m_Localized", string(line))])]),
            ),
        ])
    };
    let i2 = object(vec![(
        "mSource",
        object(vec![
            (
                "mLanguages",
                array(vec![
                    object(vec![("Code", string("en"))]),
                    object(vec![("Code", string("ar"))]),
                ]),
            ),
            (
                "mTerms",
                array(vec![
                    object(vec![
                        ("Term", string("technical_key")),
                        (
                            "Languages",
                            array(vec![string("Come in."), string("تفضل بالدخول.")]),
                        ),
                    ]),
                    object(vec![
                        ("TermType", TypeValue::Signed(1)),
                        (
                            "Languages",
                            array(vec![string("A sprite."), string("صورة.")]),
                        ),
                    ]),
                ]),
            ),
        ]),
    )]);
    let mut scan = Scan {
        options: options(Some("ar")),
        cancelled: &|| false,
        lines: Default::default(),
        rejected: Default::default(),
        report: Report::default(),
        remaining: OUTPUT_BYTES_BY_TIER,
        next_order: 0,
        staging: None,
    };
    let file = Arc::new(FileLocation {
        file: "resources.assets".into(),
        entry: None,
    });
    let mut object_text = ObjectText {
        scan: &mut scan,
        file: &file,
        id: 1,
    };
    object_text.script(
        &table("ar", "اتبعني."),
        Some(("UnityEngine.Localization.Tables", "StringTable")),
    );
    object_text.script(
        &table("en", "Follow me."),
        Some(("UnityEngine.Localization.Tables", "StringTable")),
    );
    object_text.script(&i2, Some(("I2.Loc", "LanguageSourceAsset")));
    object_text.script(
        &object(vec![
            ("m_text", string("On/Off")),
            ("m_Name", string("Editor label")),
        ]),
        Some(("TMPro", "TextMeshProUGUI")),
    );
    assert_eq!(scan.lines.len(), 3);
    assert_eq!(
        scan.lines["On/Off"].origins.first().unwrap().1.source,
        Source::TextMeshPro
    );
    assert_eq!(
        scan.lines["اتبعني."].origins.first().unwrap().1.source,
        Source::UnityLocalization
    );
    assert_eq!(
        scan.lines["تفضل بالدخول."]
            .origins
            .first()
            .unwrap()
            .1
            .source,
        Source::I2Localization
    );
}

fn managed_dll(hostile: bool, ui: bool) -> Vec<u8> {
    managed_dll_with_method(hostile, ui, None)
}

fn managed_dll_with_method(hostile: bool, ui: bool, module: Option<&str>) -> Vec<u8> {
    use clrmeta::tables::{CustomAttributeRow, FieldRow, MethodDefRow, TypeDefRow, TypeRefRow};
    use clrmeta::writer::Writer;
    use clrmeta::{
        BlobHeap, CodedIndex, MetadataRoot, StreamHeader, StringsHeap, TableId, TablesHeader,
    };

    let mut strings = StringsHeap::new();
    let mut blobs = BlobHeap::new();
    let unity = strings.add("UnityEngine");
    let mono = strings.add("MonoBehaviour");
    let namespace = strings.add(if module.is_some() {
        "System.Reflection"
    } else if ui {
        "UnityEngine.UI"
    } else {
        "Synthetic"
    });
    let behaviour = strings.add(module.unwrap_or(if ui { "Text" } else { "Dialogue" }));
    let count = strings.add("count");
    let message = strings.add(if ui { "m_Text" } else { "message" });
    let array = strings.add("choices");
    let serialize_field = strings.add("SerializeField");
    let method = strings.add(if module.is_some() {
        "GetPEKind"
    } else {
        ".ctor"
    });
    let method_signature = blobs.add(&[0x20, 2, 1, 0x10, 0x11, 4, 0x10, 0x11, 8]);
    let int_signature = blobs.add(&[0x06, 0x08]);
    let str_signature = blobs.add(&[0x06, 0x0e]);
    let list_signature = blobs.add(&[0x06, 0x1d, 0x0e]);
    let mut row_counts = [0; 64];
    row_counts[TableId::TypeRef as usize] = 1;
    row_counts[TableId::TypeDef as usize] = if ui { 2 } else { 1 };
    row_counts[TableId::MethodDef as usize] = u32::from(ui || module.is_some());
    row_counts[TableId::CustomAttribute as usize] = u32::from(ui);
    row_counts[TableId::Field as usize] = if hostile { u32::MAX } else { 3 };
    let header = TablesHeader {
        reserved: 0,
        major_version: 2,
        minor_version: 0,
        heap_sizes: 0,
        reserved2: 1,
        valid: row_counts
            .iter()
            .enumerate()
            .fold(0, |mask, (index, count)| {
                mask | if *count > 0 { 1 << index } else { 0 }
            }),
        sorted: 0,
        row_counts,
        uncompressed: false,
    };
    let mut tables = Writer::new();
    header.write_to(&mut tables);
    let context = header.context();
    TypeRefRow {
        type_name: mono,
        type_namespace: unity,
        ..TypeRefRow::default()
    }
    .write(&mut tables, &context);
    TypeDefRow {
        type_name: behaviour,
        type_namespace: namespace,
        field_list: 1,
        method_list: 1,
        extends: CodedIndex {
            table: Some(TableId::TypeRef),
            row: 1,
        },
        ..TypeDefRow::default()
    }
    .write(&mut tables, &context);
    if ui {
        TypeDefRow {
            type_name: serialize_field,
            type_namespace: unity,
            field_list: 4,
            method_list: 1,
            ..TypeDefRow::default()
        }
        .write(&mut tables, &context);
    }
    for (name, signature) in [
        (count, int_signature),
        (message, str_signature),
        (array, list_signature),
    ] {
        FieldRow {
            flags: if ui && name == message { 1 } else { 6 },
            name,
            signature,
        }
        .write(&mut tables, &context);
    }
    if ui || module.is_some() {
        MethodDefRow {
            name: method,
            flags: 6,
            signature: method_signature,
            param_list: 1,
            ..MethodDefRow::default()
        }
        .write(&mut tables, &context);
    }
    if ui {
        CustomAttributeRow {
            parent: CodedIndex {
                table: Some(TableId::Field),
                row: 2,
            },
            attr_type: CodedIndex {
                table: Some(TableId::MethodDef),
                row: 1,
            },
            value: blobs.add(&[1, 0, 0, 0]),
        }
        .write(&mut tables, &context);
    }
    let streams = [
        ("#~", tables.as_slice()),
        ("#Strings", strings.data()),
        ("#Blob", blobs.data()),
    ];
    let mut root = MetadataRoot {
        major_version: 1,
        minor_version: 1,
        reserved: 0,
        version: "v4.0.30319".into(),
        flags: 0,
        streams: streams
            .iter()
            .map(|(name, raw)| StreamHeader {
                offset: 0,
                size: raw.len() as u32,
                name: (*name).into(),
            })
            .collect(),
    };
    let mut offset = root.header_size();
    for stream in &mut root.streams {
        stream.offset = offset as u32;
        offset += stream.size as usize;
    }
    let mut metadata = root.write();
    for (_, raw) in streams {
        metadata.extend(raw);
    }

    let mut pe = vec![0; 512];
    let set32 =
        |pe: &mut [u8], at, value: u32| pe[at..at + 4].copy_from_slice(&value.to_le_bytes());
    pe[..2].copy_from_slice(b"MZ");
    set32(&mut pe, 0x3c, 0x80);
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x86] = 1; // one section
    pe[0x94] = 224; // optional header size
    let optional = 0x98;
    pe[optional..optional + 2].copy_from_slice(&0x10b_u16.to_le_bytes());
    set32(&mut pe, optional + 92, 16);
    set32(&mut pe, optional + 96 + 14 * 8, 0x2000);
    set32(&mut pe, optional + 96 + 14 * 8 + 4, 72);
    let section = optional + 224;
    set32(&mut pe, section + 12, 0x2000);
    set32(&mut pe, section + 16, 72 + metadata.len() as u32);
    set32(&mut pe, section + 20, 512);
    pe.resize(512 + 72, 0);
    set32(&mut pe, 512, 72);
    set32(&mut pe, 520, 0x2000 + 72);
    set32(&mut pe, 524, metadata.len() as u32);
    pe.extend(metadata);
    pe
}

#[test]
fn the_mono_preloader_requires_the_method_on_reflection_module() {
    let temp = tempfile::tempdir().unwrap();
    let dll = temp.path().join("mscorlib.dll");
    for (image, expected) in [
        (managed_dll(false, false), Some(false)),
        (
            managed_dll_with_method(false, false, Some("Other")),
            Some(false),
        ),
        (
            managed_dll_with_method(false, false, Some("Module")),
            Some(true),
        ),
        (managed_dll(true, false), None),
        (b"not a PE".to_vec(), None),
    ] {
        fs::write(&dll, image).unwrap();
        assert_eq!(super::has_get_pe_kind(&dll).ok(), expected);
    }
}

#[test]
fn stripped_mono_uses_managed_field_order_and_refuses_hostile_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("Managed")).unwrap();
    let dll = root.join("Managed/Example.dll");
    fs::write(&dll, managed_dll(false, false)).unwrap();
    let mut fields = Vec::new();
    fields.extend(7_i32.to_le_bytes());
    s(&mut fields, "Which way now?");
    fields.extend(2_i32.to_le_bytes());
    s(&mut fields, "To the left.");
    s(&mut fields, "To the right.");
    let mut bad = fields.clone();
    bad.truncate(bad.len() - 4);
    let shared = serialized(
        22,
        "2022.3.62f1",
        &[(114, &[]), (115, &[])],
        &[
            (1, 0, mono_behaviour(2, 0, &fields)),
            (2, 1, mono_script("Synthetic", "Dialogue", "Example.dll")),
            (3, 0, mono_behaviour(2, 0, &bad)),
        ],
        None,
    );
    fs::write(root.join("resources.assets"), shared).unwrap();
    let report = read_game(root, options(None));
    assert_eq!(report.lines.len(), 3, "{:?}", report.issues);
    assert_eq!(report.lines[0].text, "Which way now?");
    assert_eq!(report.lines[0].origins[0].field, "/message");
    assert!(report.lines.iter().all(|line| line.origins.len() == 1));
    assert!(report
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::InvalidData)));
    fs::write(&dll, managed_dll(true, false)).unwrap();
    let hostile = read_game(root, options(None));
    assert!(hostile.lines.is_empty());
    assert!(hostile
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::Limit)));
    fs::write(&dll, b"MZ").unwrap();
    let truncated = read_game(root, options(None));
    assert!(truncated.lines.is_empty());
    assert!(truncated
        .issues
        .values()
        .any(|kinds| kinds.contains_key(&IssueKind::InvalidData)));
}

#[test]
fn keeps_display_names_and_both_newline_lookup_forms() {
    let temp = tempfile::tempdir().unwrap();
    let objects = [
        (
            1,
            0,
            asset(
                "dialogue.json",
                r#"{"name":"Samara","m_Name":"Editor label","text":"Open the door.\\nCome in.","path":"C:\\new\\scene.txt"}"#,
            ),
        ),
        (
            2,
            0,
            asset(
                "dialogue.csv",
                r#"key,text
speaker,Keep walking.\nWe are almost there.
"#,
            ),
        ),
        (3, 0, asset("dialogue.txt", r"Hold on.\nI will help.")),
    ];
    fs::write(
        temp.path().join("resources.assets"),
        serialized(22, "2022.3.62f1", &[(49, &[])], &objects, None),
    )
    .unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(report.lines.len(), 4);
    assert!(report.lines.iter().any(|line| line.text == "Samara"));
    for (raw, rendered) in [
        (r"Open the door.\nCome in.", "Open the door.\nCome in."),
        (
            r"Keep walking.\nWe are almost there.",
            "Keep walking.\nWe are almost there.",
        ),
        (r"Hold on.\nI will help.", "Hold on.\nI will help."),
    ] {
        let line = report.lines.iter().find(|line| line.text == raw).unwrap();
        assert_eq!(line.display_text(), rendered);
        assert_ne!(
            crate::text::translation_line(raw, "answer"),
            crate::text::translation_line(rendered, "answer")
        );
    }
    for path in [
        r"C:\new\scene.txt",
        r"textures\new.tex",
        r"..\save",
        r"\\host\share",
    ] {
        assert!(!super::strings::candidate(path, Source::ScriptField));
    }
    assert!(super::strings::candidate(
        r"Bonjour\nVoyageur",
        Source::ScriptField
    ));
}

#[test]
fn display_scan_keeps_a_verified_mono_prefix_and_counts_outcomes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("Managed")).unwrap();
    fs::write(root.join("Managed/Example.dll"), managed_dll(false, true)).unwrap();
    let fields = |line| {
        let mut fields = 7_i32.to_le_bytes().to_vec();
        s(&mut fields, line);
        fields.extend((-1_i32).to_le_bytes()); // invalid unrelated array
        fields
    };
    let assets = serialized(
        22,
        "2022.3.62f1",
        &[(114, &[]), (115, &[])],
        &[
            (1, 0, mono_behaviour(3, 0, &fields("Please come in."))),
            (2, 0, mono_behaviour(3, 0, &fields(""))),
            (3, 1, mono_script("UnityEngine.UI", "Text", "Example.dll")),
            (4, 0, mono_behaviour(3, 0, &[])),
        ],
        None,
    );
    fs::write(root.join("resources.assets"), assets).unwrap();
    let report = read_game(root, options(None));
    let stats = &report.display[&Source::Ugui];
    assert_eq!(
        (stats.found, stats.decoded, stats.retained, stats.rejected),
        (3, 2, 1, 1)
    );
    assert_eq!(stats.failed[&IssueKind::InvalidData], 1);
    assert_eq!(report.lines[0].text, "Please come in.");
}

#[test]
fn filters_structural_word_lists_and_logs_and_prioritizes_high_value_sources() {
    let temp = tempfile::tempdir().unwrap();
    let words: String = ('a'..='z')
        .flat_map(|a| ('a'..='f').map(move |b| format!("word{a}{b}\n")))
        .collect();
    let log = "2040-03-01T01:02:03 Transport connected.\n".repeat(28);
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[
            (1, 0, asset("blob1", &words)),
            (2, 0, asset("blob2", &log)),
            (3, 0, asset("blob3", "At the station, look for the clock.")),
            (4, 0, asset("blob4.json", r#"{"title":"Walk south."}"#)),
        ],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(
        report.plain_artifacts[&super::PlainArtifact::WordList],
        (1, 156)
    );
    assert_eq!(report.plain_artifacts[&super::PlainArtifact::Log], (1, 28));
    assert_eq!(
        report
            .pretranslation_lines()
            .map(|x| x.text.as_str())
            .collect::<Vec<_>>(),
        vec!["Walk south.", "At the station, look for the clock."]
    );
}

#[test]
fn grouped_dictionary_is_skipped_but_compact_text_in_scene_order_stays() {
    let temp = tempfile::tempdir().unwrap();
    let alphabet = ('a'..='r').collect::<Vec<_>>();
    let word = |initial, index: usize| {
        format!(
            "{initial}{}\u{0301}{}\n",
            alphabet[index / alphabet.len()],
            alphabet[index % alphabet.len()]
        )
    };
    let count = alphabet.len().pow(2);
    let dictionary: String = alphabet
        .iter()
        .rev()
        .flat_map(|&initial| (0..count).rev().map(move |i| (initial, i)))
        .map(|(initial, i)| word(initial, i))
        .collect();
    let scene: String = (0..count)
        .flat_map(|i| alphabet.iter().map(move |&initial| (initial, i)))
        .map(|(initial, i)| format!("{}!\n", word(initial, i).trim_end()))
        .collect();
    let data_rows: String = dictionary
        .lines()
        .map(|row| format!("{row},42\n"))
        .collect();
    fs::write(
        temp.path().join("resources.assets"),
        serialized(
            22,
            "2022.3.62f1",
            &[(49, &[])],
            &[
                (1, 0, asset("blob1", &dictionary)),
                (2, 0, asset("blob2", &scene)),
                (3, 0, asset("blob3", &data_rows)),
            ],
            None,
        ),
    )
    .unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(
        report.plain_artifacts[&super::PlainArtifact::WordList],
        (1, alphabet.len() * count)
    );
    assert_eq!(report.lines.len(), 2 * alphabet.len() * count);
    assert_eq!(
        report
            .lines
            .iter()
            .filter(|line| line.text.ends_with('!'))
            .count(),
        alphabet.len() * count
    );
}

#[test]
fn skips_animation_data_and_type_names() {
    let temp = tempfile::tempdir().unwrap();
    let atlas =
        "\nfigure.png\nsize: 1024,512\nformat: RGBA8888\nleft arm\n  rotate: false\n  xy: 2, 4\n";
    let packed = "figure.png\nsize:1024,512\nfilter:Linear,Linear\nleft arm\nbounds:2,4,30,40\n";
    let skeleton = r#"{"skeleton":{"spine":"4.1"},"bones":[{"name":"left arm"}],
        "skins":{"atk-boost":{"x":"left"},"def-boost":{"x":"right"}}}"#;
    let words = r#"{"kind":"Example.Ui.Panel+Row, Example.Core","type":"Example.Panel, Core, Version=1.0.0.0",
        "listener":"Panel`1, Assembly-CSharp","tile":"Example.Tile`1, Example.2D.Core",
        "from":"3e5f5442-8668-4b27-a940-df99bad7e831","title":"Walk south, slowly."}"#;
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[
            (1, 0, asset("figure.atlas", atlas)),
            (2, 0, asset("figure2.atlas", packed)),
            (3, 0, asset("figure", skeleton)),
            (4, 0, asset("words", words)),
        ],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(
        report
            .pretranslation_lines()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["Walk south, slowly."]
    );
    assert!(report.locales.is_empty());
}

#[test]
fn field_names_like_language_codes_do_not_hide_text() {
    let temp = tempfile::tempdir().unwrap();
    let labels = r#"{"No":"Not now.","Up":"Go up.","door":"Open the door.","lamp":"Light the lamp.",
        "road":"Take the road.","tree":"Climb the tree.","wall":"Follow the wall."}"#;
    let records = "name,id,mag_hp,mag_mind,note\nOld clock,4,2,3,It still works.\n";
    let languages = "Key,JP,EN\ndoor,Ouvrez la porte.,Wrong column.\n";
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[
            (1, 0, asset("labels", labels)),
            (2, 0, asset("records.csv", records)),
            (3, 0, asset("languages.csv", languages)),
            (4, 0, asset("LineBreaking Leading Characters", "([ab")),
        ],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let known = |label: &str| {
        ["no", "up", "id", "en", "jp"]
            .contains(&label.to_ascii_lowercase().as_str())
            .then(|| label.to_ascii_lowercase())
    };
    let mut selected = options(Some("jp"));
    selected.locale_key = Some(&known);
    let report = read_game(temp.path(), selected);
    let mut lines: Vec<_> = report.lines.iter().map(|line| line.text.as_str()).collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            "Climb the tree.",
            "Follow the wall.",
            "Go up.",
            "It still works.",
            "Light the lamp.",
            "Not now.",
            "Old clock",
            "Open the door.",
            "Ouvrez la porte.",
            "Take the road.",
        ]
    );
}

#[test]
fn earlier_plain_text_cannot_exhaust_the_ordered_ui_budget() {
    use super::{FileLocation, Scan, OUTPUT_BYTES_BY_TIER};
    use std::sync::Arc;

    let file = Arc::new(FileLocation {
        file: "synthetic.assets".into(),
        entry: None,
    });
    let mut scan = Scan {
        options: options(None),
        cancelled: &|| false,
        lines: Default::default(),
        rejected: Default::default(),
        report: Default::default(),
        remaining: OUTPUT_BYTES_BY_TIER,
        next_order: 0,
        staging: None,
    };
    scan.remaining[4] = 0;
    assert_eq!(
        scan.add(&file, 0, "line 1", Source::TextAssetPlain, "Plain text."),
        Err(IssueKind::Limit)
    );
    assert!(scan.report.hit_limit());
    for id in 0..64 {
        assert_eq!(
            scan.add(&file, id, "m_Text", Source::Ugui, "Repeated label."),
            Ok(true)
        );
    }
    assert_eq!(scan.lines["Repeated label."].origins.len(), 3);
    assert_eq!(
        scan.add(&file, 65, "m_text", Source::TextMeshPro, "Another label."),
        Ok(true)
    );

    let temp = tempfile::tempdir().unwrap();
    let data = serialized(
        22,
        "2022.3.62f1",
        &[(49, &[])],
        &[(1, 0, asset("dialogue.txt", "Wait by the door.\nAfter you."))],
        None,
    );
    fs::write(temp.path().join("resources.assets"), data).unwrap();
    let report = read_game(temp.path(), options(None));
    assert_eq!(
        report
            .pretranslation_lines()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["Wait by the door.", "After you."]
    );
}

#[test]
fn all_readable_rows_are_offered_in_priority_and_file_order() {
    let folder = tempfile::tempdir().unwrap();
    let plain: String = (0..25_200)
        .rev()
        .map(|i| format!("Read message {i} before leaving.\n"))
        .collect();
    fs::write(
        folder.path().join("resources.assets"),
        serialized(
            22,
            "2022.3.62f1",
            &[(49, &[])],
            &[
                (1, 0, asset("plain.txt", &plain)),
                (
                    2,
                    0,
                    asset("buttons.json", r#"["Open the door.","Go east."]"#),
                ),
            ],
            None,
        ),
    )
    .unwrap();
    let report = read_game(folder.path(), options(None));
    let mut ordered = report.pretranslation_lines().map(|line| line.text.as_str());
    assert_eq!(ordered.next(), Some("Open the door."));
    assert_eq!(ordered.next(), Some("Go east."));
    assert_eq!(ordered.next(), Some("Read message 25199 before leaving."));
    assert_eq!(ordered.count(), 25_199);
    assert_eq!(
        report.pretranslation_lines().last().unwrap().text,
        "Read message 0 before leaving."
    );
    assert!(!report.hit_limit());
}

#[test]
fn numeric_keys_and_id_fields_do_not_become_display_text() {
    let folder = tempfile::tempdir().unwrap();
    let table: String = (10..22)
        .map(|i| format!("{i}\tWait at gate {i}.\tBring the key.\n"))
        .collect();
    let labels = r#"{"speakerId":"Internal speaker key","item_ID":"Internal item key","name":"The old key","VALID":"The door still opens."}"#;
    fs::write(
        folder.path().join("resources.assets"),
        serialized(
            22,
            "2022.3.62f1",
            &[(49, &[])],
            &[
                (1, 0, asset("unnamed_table", &table)),
                (2, 0, asset("labels.json", labels)),
                (3, 0, asset("other", "Turn left\tthen go north.")),
            ],
            None,
        ),
    )
    .unwrap();
    let report = read_game(folder.path(), options(None));
    let rows: Vec<_> = report
        .pretranslation_lines()
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(
        &rows[..3],
        ["Wait at gate 10.", "Bring the key.", "Wait at gate 11."]
    );
    assert!(rows.contains(&"The old key") && rows.contains(&"The door still opens."));
    assert!(rows.contains(&"Turn left\tthen go north."));
    assert_eq!(rows.len(), 16);
}

#[test]
fn a_locale_suffix_next_to_a_matching_stem_is_not_a_metadata_id() {
    let folder = tempfile::tempdir().unwrap();
    let json = r#"{"dialogue-id":"Ayo kita berangkat.","dialogue-en":"Let's go.","room_id":"Hidden marker","name":"Gerbang lama"}"#;
    let csv = "item_id,text_id,text_en,title-id,title-en\na,Silakan masuk.,Please enter.,Gerbang utara,North gate";
    fs::write(
        folder.path().join("resources.assets"),
        serialized(
            22,
            "2022.3.62f1",
            &[(49, &[])],
            &[
                (1, 0, asset("labels.json", json)),
                (2, 0, asset("table.csv", csv)),
            ],
            None,
        ),
    )
    .unwrap();
    let scan = |language| {
        read_game(folder.path(), options(language))
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        scan(Some("id")),
        [
            "Ayo kita berangkat.",
            "Gerbang lama",
            "Silakan masuk.",
            "Gerbang utara"
        ]
    );
    assert_eq!(
        scan(Some("en")),
        ["Let's go.", "Gerbang lama", "Please enter.", "North gate"]
    );
    assert_eq!(scan(None), ["Gerbang lama"]);
}

#[test]
fn staged_scan_matches_direct_locale_scan_for_all_table_kinds() {
    use super::format::type_tree::{TypeField, TypeValue};
    use super::strings::ObjectText;
    use super::{read_game_staged_until, FileLocation, Scan};
    use std::sync::Arc;

    // File-based test covering CSV locale tables, JSON locale objects,
    // JSON `"locale"` objects, paired localized fields, and overlapping
    // non-table text.
    let folder = tempfile::tempdir().unwrap();
    let dialogue = r#"["扉を開けてください。","一緒に村へ帰りましょう。","共通の台詞です。"]"#;
    let csv = "key,en,ja\na,Hidden English,あなたの出番です。\nb,Shared line.,共通の台詞です。";
    let loc_json = r#"{"en":"English greeting.","ja":"こんにちは、旅人さん。"}"#;
    let single_ja = r#"{"locale":"ja","lines":["古い地図を見つけた。"]}"#;
    let single_en = r#"{"locale":"en","lines":["Found an old map."]}"#;
    let paired = r#"{"dialogue-id":"Ayo kita berangkat.","dialogue-en":"Let's go.","dialogue-ja":"出発しましょう。","name":"Gerbang lama"}"#;
    fs::write(
        folder.path().join("resources.assets"),
        serialized(
            22,
            "2022.3.62f1",
            &[(49, &[])],
            &[
                (1, 0, asset("scene.json", dialogue)),
                (2, 0, asset("table.csv", csv)),
                (3, 0, asset("loc.json", loc_json)),
                (4, 0, asset("ja.json", single_ja)),
                (5, 0, asset("en.json", single_en)),
                (6, 0, asset("paired.json", paired)),
            ],
            None,
        ),
    )
    .unwrap();

    for selected in ["ja", "en"] {
        let direct = read_game(folder.path(), options(Some(selected)));
        let staged = read_game_staged_until(folder.path(), options(None), &|| false);
        assert!(!staged.tables_limited());
        // Before finishing, staged.report() holds only non-table lines (matching pass 1).
        let pass1 = read_game(folder.path(), options(None));
        assert_eq!(staged.report().lines, pass1.lines);
        assert_eq!(staged.report().locales, pass1.locales);
        let finished = staged.finish(Some(selected), None, &|_| true);
        assert_eq!(finished.lines, direct.lines, "locale={selected}");
        assert_eq!(finished.locales, direct.locales, "locale={selected}");
        assert_eq!(finished.issues, direct.issues, "locale={selected}");
        assert_eq!(
            finished.hit_limit(),
            direct.hit_limit(),
            "locale={selected}"
        );
    }

    // Object-level test covering Unity StringTable and I2.Loc tables.
    let object = |fields: Vec<(&str, TypeValue)>| {
        TypeValue::Object(
            fields
                .into_iter()
                .map(|(name, value)| TypeField {
                    name: name.into(),
                    value,
                })
                .collect(),
        )
    };
    let string = |text: &str| TypeValue::String(text.to_owned());
    let array = TypeValue::Array;
    let table = |tag, line| {
        object(vec![
            ("m_LocaleId", object(vec![("m_Code", string(tag))])),
            (
                "m_TableData",
                array(vec![object(vec![("m_Localized", string(line))])]),
            ),
        ])
    };
    let i2 = object(vec![(
        "mSource",
        object(vec![
            (
                "mLanguages",
                array(vec![
                    object(vec![("Code", string("en"))]),
                    object(vec![("Code", string("ja"))]),
                ]),
            ),
            (
                "mTerms",
                array(vec![object(vec![
                    ("Term", string("greeting")),
                    (
                        "Languages",
                        array(vec![string("Welcome back."), string("おかえりなさい。")]),
                    ),
                ])]),
            ),
        ]),
    )]);
    let file = Arc::new(FileLocation {
        file: "resources.assets".into(),
        entry: None,
    });
    let run_objects = |stage: bool, locale: Option<&str>| {
        let mut scan = Scan::new(options(locale), &|| false, stage);
        let mut object_text = ObjectText {
            scan: &mut scan,
            file: &file,
            id: 1,
        };
        object_text.script(
            &table("ja", "ここが入口です。"),
            Some(("UnityEngine.Localization.Tables", "StringTable")),
        );
        object_text.script(
            &table("en", "This is the entrance."),
            Some(("UnityEngine.Localization.Tables", "StringTable")),
        );
        object_text.script(&i2, Some(("I2.Loc", "LanguageSourceAsset")));
        let staging = scan.staging.take().unwrap_or_default();
        let (report, line_orders) = scan.into_report();
        super::StagedReport {
            report,
            line_orders,
            staging,
        }
    };
    for selected in ["ja", "en"] {
        let direct = run_objects(false, Some(selected)).into_report();
        let finished = run_objects(true, None).finish(Some(selected), None, &|_| true);
        assert_eq!(finished.lines, direct.lines, "object locale={selected}");
        assert_eq!(finished.locales, direct.locales, "object locale={selected}");
        assert_eq!(finished.issues, direct.issues, "object locale={selected}");
    }
}

fn assert_reports_identical(serial: &super::Report, parallel: &super::Report) {
    assert_eq!(parallel.serialized_files, serial.serialized_files);
    assert_eq!(parallel.output_limited, serial.output_limited);
    assert_eq!(parallel.lines, serial.lines);
    assert_eq!(parallel.issues, serial.issues);
    assert_eq!(parallel.locales, serial.locales);
    assert_eq!(parallel.plain_artifacts, serial.plain_artifacts);
    assert_eq!(parallel.display.len(), serial.display.len());
    for (source, s_stats) in &serial.display {
        let p_stats = parallel
            .display
            .get(source)
            .expect("missing display source in parallel report");
        assert_eq!(p_stats.found, s_stats.found);
        assert_eq!(p_stats.decoded, s_stats.decoded);
        assert_eq!(p_stats.rejected, s_stats.rejected);
        assert_eq!(p_stats.retained, s_stats.retained);
        assert_eq!(p_stats.failed, s_stats.failed);
    }
}

fn run_with_workers(
    root: &std::path::Path,
    opts: Options<'_>,
    workers: usize,
    limits: super::containers::ScanLimits,
) -> (super::Report, usize) {
    let mut scan = super::Scan::new(opts, &|| false, false);
    let builds = super::containers::scan_game_configured_for_test(root, &mut scan, workers, limits);
    (scan.into_report().0, builds)
}

fn tmp_tree_nodes() -> Vec<TreeNode> {
    vec![
        TreeNode("MonoBehaviour", "Base", 0, -1, false),
        TreeNode("PPtr<GameObject>", "m_GameObject", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("UInt8", "m_Enabled", 1, 1, true),
        TreeNode("PPtr<MonoScript>", "m_Script", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("string", "m_Name", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
        TreeNode("string", "m_text", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
    ]
}

fn dialogue_tree_nodes() -> Vec<TreeNode> {
    vec![
        TreeNode("MonoBehaviour", "Base", 0, -1, false),
        TreeNode("PPtr<GameObject>", "m_GameObject", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("UInt8", "m_Enabled", 1, 1, true),
        TreeNode("PPtr<MonoScript>", "m_Script", 1, 12, false),
        TreeNode("int", "m_FileID", 2, 4, false),
        TreeNode("SInt64", "m_PathID", 2, 8, false),
        TreeNode("string", "m_Name", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
        TreeNode("string", "speaker", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
        TreeNode("string", "line", 1, -1, false),
        TreeNode("Array", "Array", 2, -1, true),
        TreeNode("int", "size", 3, 4, false),
        TreeNode("char", "data", 3, 1, false),
    ]
}

fn multi_entry_bundle_lz4(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut offsets = Vec::new();
    for (name, data) in entries {
        let start = raw.len() as u64;
        raw.extend_from_slice(data);
        offsets.push((*name, start, data.len() as u64));
    }
    let chunks: Vec<_> = raw
        .chunks(4096)
        .map(|chunk| (chunk.len(), compressed(2, chunk)))
        .collect();
    let mut table = vec![0; 16];
    table.extend((chunks.len() as u32).to_be_bytes());
    for (len, block) in &chunks {
        table.extend((*len as u32).to_be_bytes());
        table.extend((block.len() as u32).to_be_bytes());
        table.extend(2_u16.to_be_bytes());
    }
    table.extend((offsets.len() as u32).to_be_bytes());
    for (name, offset, size) in offsets {
        table.extend(offset.to_be_bytes());
        table.extend(size.to_be_bytes());
        table.extend(4_u32.to_be_bytes());
        table.extend(name.as_bytes());
        table.push(0);
    }
    let directory = compressed(2, &table);
    let mut bytes = b"UnityFS\0".to_vec();
    bytes.extend(7_u32.to_be_bytes());
    bytes.extend(b"5.x.x\x002022.3.10f1\0");
    let size_pos = bytes.len();
    bytes.extend([0; 8]);
    bytes.extend((directory.len() as u32).to_be_bytes());
    bytes.extend((table.len() as u32).to_be_bytes());
    bytes.extend(0x42_u32.to_be_bytes());
    pad(&mut bytes, 16);
    bytes.extend(&directory);
    for (_, block) in chunks {
        bytes.extend(block);
    }
    let len = bytes.len() as u64;
    bytes[size_pos..size_pos + 8].copy_from_slice(&len.to_be_bytes());
    bytes
}

#[test]
fn parallel_and_serial_scans_produce_identical_reports_on_synthetic_player() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("Player_Data");
    let streaming = data.join("StreamingAssets");
    fs::create_dir_all(&streaming).unwrap();

    let tmp_tree = tmp_tree_nodes();
    let dlg_tree = dialogue_tree_nodes();

    for f in 0..12 {
        let mut objects = vec![
            (
                1,
                0,
                mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
            ),
            (2, 0, mono_script("Game", "Dialogue", "Assembly-CSharp.dll")),
        ];
        let mut next_id = 10_i64;
        for i in 0..20 {
            let mut fields = Vec::new();
            s(
                &mut fields,
                &format!("Label from file {f} item {i} ready to play."),
            );
            objects.push((next_id, 1, mono_behaviour(1, 0, &fields)));
            next_id += 1;
        }
        // Shared line across files to exercise origin order & deduplication.
        let mut shared_fields = Vec::new();
        s(&mut shared_fields, "Shared UI button across files.");
        objects.push((next_id, 1, mono_behaviour(1, 0, &shared_fields)));
        next_id += 1;

        for i in 0..5 {
            let mut fields = Vec::new();
            s(&mut fields, "Guide");
            s(
                &mut fields,
                &format!("Dialogue line {f}-{i} waiting at the gate."),
            );
            objects.push((next_id, 2, mono_behaviour(2, 0, &fields)));
            next_id += 1;
        }
        let csv = format!(
            "key,en,ja\nrow_{f}_a,\"English line {f}.\",\"日本語の台詞{f}。\"\nrow_{f}_b,\"Second English {f}.\",\"次の台詞{f}。\"\n"
        );
        objects.push((next_id, 3, asset(&format!("table_{f}.csv"), &csv)));
        next_id += 1;
        let json = format!(r#"[{{"id":"k{f}","text":"Story entry {f} in JSON."}}]"#);
        objects.push((next_id, 3, asset(&format!("story_{f}.json"), &json)));

        let bytes = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree), (114, &dlg_tree), (49, &[])],
            &objects,
            None,
        );
        fs::write(data.join(format!("sharedassets{f:02}.assets")), bytes).unwrap();
    }
    // Include one corrupt loose file to verify identical issue accounting.
    fs::write(data.join("sharedassets99.assets"), b"not-a-valid-asset").unwrap();

    for b in 0..6 {
        let mut objects = vec![(
            1,
            0,
            mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
        )];
        for i in 0..25 {
            let mut fields = Vec::new();
            s(
                &mut fields,
                &format!("Bundle {b} prompt {i}: open the ancient door."),
            );
            objects.push((10 + i as i64, 1, mono_behaviour(1, 0, &fields)));
        }
        let raw = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree)],
            &objects,
            None,
        );
        fs::write(
            streaming.join(format!("pack_{b:02}.bundle")),
            bundle(&raw, 2, false, false),
        )
        .unwrap();
    }
    fs::write(streaming.join("corrupt.bundle"), b"not-a-bundle").unwrap();

    let limits = super::containers::ScanLimits::default();
    let (serial, _) = run_with_workers(root, options(Some("en")), 1, limits);
    let (parallel, _) = run_with_workers(root, options(Some("en")), 4, limits);
    assert_eq!(serial.serialized_files, 18);
    assert!(!serial.lines.is_empty());
    assert!(!serial.issues.is_empty());
    assert!(!serial.locales.is_empty());
    assert_reports_identical(&serial, &parallel);

    // Also verify single multi-entry UnityFS bundle (data.unity3d path).
    let bundle_dir = tempfile::tempdir().unwrap();
    let mut raw_entries = Vec::new();
    for e in 0..6 {
        let mut objects = vec![(
            1,
            0,
            mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
        )];
        for i in 0..10 {
            let mut fields = Vec::new();
            s(
                &mut fields,
                &format!("Entry {e} line {i} inside data bundle."),
            );
            objects.push((10 + i as i64, 1, mono_behaviour(1, 0, &fields)));
        }
        raw_entries.push((
            format!("CAB-entry-{e:02}"),
            serialized(
                22,
                "2022.3.10f1",
                &[(115, &[]), (114, &tmp_tree)],
                &objects,
                None,
            ),
        ));
    }
    let refs: Vec<(&str, &[u8])> = raw_entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    fs::write(
        bundle_dir.path().join("data.unity3d"),
        multi_entry_bundle_lz4(&refs),
    )
    .unwrap();
    let (single_serial, _) = run_with_workers(bundle_dir.path(), options(Some("en")), 1, limits);
    let (single_parallel, _) = run_with_workers(bundle_dir.path(), options(Some("en")), 4, limits);
    assert_eq!(single_serial.serialized_files, 6);
    assert_reports_identical(&single_serial, &single_parallel);
}

#[test]
fn parallel_and_serial_scans_hit_limits_at_identical_truncation_point() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("Player_Data");
    let streaming = data.join("StreamingAssets");
    fs::create_dir_all(&streaming).unwrap();

    let tmp_tree = tmp_tree_nodes();
    for f in 0..10 {
        let mut objects = vec![
            (
                1,
                0,
                mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
            ),
            (2, 0, mono_script("Game", "Extra", "Assembly-CSharp.dll")),
        ];
        for i in 0..8 {
            let mut fields = Vec::new();
            s(
                &mut fields,
                &format!("Bounded file {f} line {i} before truncation."),
            );
            objects.push((10 + i as i64, 1, mono_behaviour(1, 0, &fields)));
        }
        let bytes = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree)],
            &objects,
            None,
        );
        fs::write(data.join(format!("sharedassets{f:02}.assets")), bytes).unwrap();
    }
    for b in 0..4 {
        let mut objects = vec![(
            1,
            0,
            mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
        )];
        let mut fields = Vec::new();
        s(&mut fields, &format!("Bundle {b} text after file cap."));
        objects.push((10, 1, mono_behaviour(1, 0, &fields)));
        let raw = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree)],
            &objects,
            None,
        );
        fs::write(
            streaming.join(format!("pack_{b:02}.bundle")),
            bundle(&raw, 2, false, false),
        )
        .unwrap();
    }

    // 1. Hit serialized-file and script-count limits.
    let tight = super::containers::ScanLimits {
        max_serialized_files: 5,
        max_bundle_entries: 4,
        max_script_count: 3,
    };
    let (serial, _) = run_with_workers(root, options(None), 1, tight);
    let (parallel, _) = run_with_workers(root, options(None), 4, tight);
    assert!(serial.hit_limit());
    assert_eq!(serial.serialized_files, 5);
    assert_reports_identical(&serial, &parallel);

    // 2. Hit per-tier output byte limit mid-scan across multiple files.
    let mut serial_scan = super::Scan::new(options(None), &|| false, false);
    serial_scan.remaining[0] = 2048;
    super::containers::scan_game_configured_for_test(
        root,
        &mut serial_scan,
        1,
        super::containers::ScanLimits::default(),
    );
    let serial_out = serial_scan.into_report().0;

    let mut parallel_scan = super::Scan::new(options(None), &|| false, false);
    parallel_scan.remaining[0] = 2048;
    super::containers::scan_game_configured_for_test(
        root,
        &mut parallel_scan,
        4,
        super::containers::ScanLimits::default(),
    );
    let parallel_out = parallel_scan.into_report().0;

    assert!(serial_out.output_limited);
    assert!(serial_out.hit_limit());
    assert_reports_identical(&serial_out, &parallel_out);
}

#[test]
fn type_tree_layouts_are_built_once_per_type_not_per_object() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("Player_Data");
    let streaming = data.join("StreamingAssets");
    fs::create_dir_all(&streaming).unwrap();

    let tmp_tree = tmp_tree_nodes();
    let dlg_tree = dialogue_tree_nodes();

    // 4 loose files + 2 bundles, each with 30 TMP objects + 20 Dialogue objects
    // = 300 typed objects across 6 files, using only 2 distinct type tree shapes.
    for f in 0..4 {
        let mut objects = vec![
            (
                1,
                0,
                mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
            ),
            (2, 0, mono_script("Game", "Dialogue", "Assembly-CSharp.dll")),
        ];
        let mut next_id = 10_i64;
        for i in 0..30 {
            let mut fields = Vec::new();
            s(&mut fields, &format!("Memo TMP {f}-{i} visible text."));
            objects.push((next_id, 1, mono_behaviour(1, 0, &fields)));
            next_id += 1;
        }
        for i in 0..20 {
            let mut fields = Vec::new();
            s(&mut fields, "Hero");
            s(&mut fields, &format!("Memo dialogue {f}-{i} spoken text."));
            objects.push((next_id, 2, mono_behaviour(2, 0, &fields)));
            next_id += 1;
        }
        let bytes = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree), (114, &dlg_tree)],
            &objects,
            None,
        );
        fs::write(data.join(format!("sharedassets{f}.assets")), bytes).unwrap();
    }
    for b in 0..2 {
        let mut objects = vec![
            (
                1,
                0,
                mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
            ),
            (2, 0, mono_script("Game", "Dialogue", "Assembly-CSharp.dll")),
        ];
        let mut next_id = 10_i64;
        for i in 0..30 {
            let mut fields = Vec::new();
            s(&mut fields, &format!("Bundle memo TMP {b}-{i} text."));
            objects.push((next_id, 1, mono_behaviour(1, 0, &fields)));
            next_id += 1;
        }
        for i in 0..20 {
            let mut fields = Vec::new();
            s(&mut fields, "Hero");
            s(&mut fields, &format!("Bundle memo dialogue {b}-{i} text."));
            objects.push((next_id, 2, mono_behaviour(2, 0, &fields)));
            next_id += 1;
        }
        let raw = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree), (114, &dlg_tree)],
            &objects,
            None,
        );
        fs::write(
            streaming.join(format!("pack_{b}.bundle")),
            bundle(&raw, 2, false, false),
        )
        .unwrap();
    }

    let limits = super::containers::ScanLimits::default();
    let (serial_report, serial_builds) = run_with_workers(root, options(None), 1, limits);
    assert_eq!(serial_report.serialized_files, 6);
    // Built exactly once per distinct type tree across all 6 files and 300 objects.
    assert_eq!(serial_builds, 2);

    let (parallel_report, parallel_builds) = run_with_workers(root, options(None), 4, limits);
    assert_reports_identical(&serial_report, &parallel_report);
    // Even if all 4 workers race on the initial miss, builds stay bounded by
    // at most types * workers (never 300 objects).
    assert!(
        (2..=8).contains(&parallel_builds),
        "expected memoised layout builds (<= 8), got {parallel_builds}"
    );
}

#[test]
fn parallel_scan_stops_promptly_when_cancelled() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = root.join("Player_Data");
    fs::create_dir_all(&data).unwrap();
    let tmp_tree = tmp_tree_nodes();
    for f in 0..16 {
        let mut objects = vec![(
            1,
            0,
            mono_script("TMPro", "TextMeshProUGUI", "Unity.TextMeshPro.dll"),
        )];
        for i in 0..10 {
            let mut fields = Vec::new();
            s(&mut fields, &format!("Cancel test {f}-{i} text."));
            objects.push((10 + i as i64, 1, mono_behaviour(1, 0, &fields)));
        }
        let bytes = serialized(
            22,
            "2022.3.10f1",
            &[(115, &[]), (114, &tmp_tree)],
            &objects,
            None,
        );
        fs::write(data.join(format!("sharedassets{f:02}.assets")), bytes).unwrap();
    }

    // Cancel immediately: parallel scan must return with zero serialized files merged.
    let mut scan_now = super::Scan::new(options(None), &|| true, false);
    super::containers::scan_game_configured_for_test(
        root,
        &mut scan_now,
        4,
        super::containers::ScanLimits::default(),
    );
    let cancelled_report = scan_now.into_report().0;
    assert_eq!(cancelled_report.serialized_files, 0);
    assert!(cancelled_report.lines.is_empty());

    // Cancel mid-scan after a few checks: fewer than all 16 files are merged.
    let polls = AtomicUsize::new(0);
    let cancel_after = || polls.fetch_add(1, Ordering::Relaxed) >= 40;
    let mut scan_mid = super::Scan::new(options(None), &cancel_after, false);
    super::containers::scan_game_configured_for_test(
        root,
        &mut scan_mid,
        4,
        super::containers::ScanLimits::default(),
    );
    let partial = scan_mid.into_report().0;
    assert!(partial.serialized_files < 16);
}
