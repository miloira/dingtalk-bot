//! `sheet` 产品（在线电子表格）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::sheet::*;
use dingtalk_bot::*;
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Respond = Box<dyn Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync>;

struct Mock {
    calls: Calls,
    respond: Respond,
}

impl ToolCaller for Mock {
    fn call(&self, product: &str, tool: &str, args: Value) -> ToolFuture {
        self.calls
            .lock()
            .unwrap()
            .push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

fn cwd(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-sheet-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bot_opts(
    opts: BotOptions,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        opts,
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_opts(BotOptions::default(), respond)
}

fn ok_bot() -> (DingTalkBot, Calls) {
    bot(|_, _| Ok(json!({ "success": true })))
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().expect("no call")
}

fn count(c: &Calls) -> usize {
    c.lock().unwrap().len()
}

/// 断言最后一次调用的 product / tool / 参数。
fn expect(c: &Calls, product: &str, tool: &str, args: Value) {
    let (p, t, a) = last(c);
    assert_eq!((p.as_str(), t.as_str()), (product, tool));
    assert_eq!(a, args, "{product}/{tool}");
}

fn ops_of(c: &Calls) -> Value {
    serde_json::from_str(last(c).2["operationsJson"].as_str().unwrap()).unwrap()
}

/* ---------------- 快捷命令 ---------------- */

#[tokio::test]
async fn list_sheets_strict_projection() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "sheets": [
            { "sheetId": "s1", "name": "Sheet1", "index": 0, "rowCount": 10, "hidden": false, "x": 1 },
            { "sheetId": "s2", "title": "汇总", "columnCount": 3 }
        ] }))
    });
    let r = b.sheet().list_sheets("node1", None).await;
    assert!(r.ok, "{r:?}");
    expect(&c, "sheet", "get_all_sheets", json!({ "nodeId": "node1" }));
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(
        d["sheets"][0],
        json!({ "sheetId": "s1", "title": "Sheet1", "index": 0, "visibility": false, "rowCount": 10 })
    );
    let r = b.sheet().list_sheets("node1", Some("汇总")).await;
    assert_eq!(
        r.data.unwrap()["sheets"],
        json!([{ "sheetId": "s2", "title": "汇总", "columnCount": 3 }])
    );
    assert!(!b.sheet().list_sheets(" ", None).await.ok);

    let (b, _) = bot(|_, _| {
        Ok(
            json!({ "success": true, "sheets": [{ "sheetId": "s1", "name": "a" }, { "sheetId": "s1", "name": "b" }] }),
        )
    });
    assert_eq!(
        b.sheet().list_sheets("n", None).await.error_code.as_deref(),
        Some("duplicate_sheet_id")
    );
}

fn cells(has_more: bool, reasons: Value) -> Value {
    json!({ "success": true, "cells": [[{ "value": "a" }, { "value": 1 }]], "colIndices": ["A", "B"], "rowIndices": [1],
        "hasMore": has_more, "truncationReasons": reasons, "resolvedRange": "A1:B1" })
}

#[tokio::test]
async fn read_strict_and_raw_range_read() {
    let (b, c) = bot(|_, _| Ok(cells(false, json!([]))));
    let r = b
        .sheet().read_range_strict(SheetReadOptions {
            node: "n".into(),
            sheet_id: Some("s1".into()),
            range: Some("A1:B1".into()),
            value_render_option: Some("raw_value".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "get_cell_infos",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A1:B1", "valueRenderOption": "raw_value" }),
    );
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert_eq!(d["rowIndices"], json!([1]));
    assert_eq!(d["resolvedRange"], "A1:B1");
    assert!(
        !b.sheet().read_range_strict(SheetReadOptions {
            node: "n".into(),
            range: Some(" ".into()),
            ..Default::default()
        })
        .await
        .ok
    );

    let (b, _) = bot(|_, _| Ok(cells(true, json!(["MAX_CELLS"]))));
    let r = b
        .sheet().read_range_strict(SheetReadOptions {
            node: "n".into(),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("incomplete_result"));

    // 原子命令 range read：原样返回（含截断），去掉空 dataValidation / hyperlink
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "cells": [[{ "value": "a", "dataValidation": { "type": null }, "hyperlink": null }, { "value": "b", "hyperlink": null }]], "hasMore": true }),
        )
    });
    let r = b
        .sheet().read_range(SheetReadOptions {
            node: "n".into(),
            range: Some("A1:B1".into()),
            ..Default::default()
        })
        .await;
    expect(
        &c,
        "sheet",
        "get_cell_infos",
        json!({ "nodeId": "n", "range": "A1:B1" }),
    );
    let d = r.data.unwrap();
    assert_eq!(d["cells"][0][0], json!({ "value": "a" }));
    assert_eq!(d["cells"][0][1], json!({ "value": "b", "hyperlink": null }));
    assert_eq!(d["hasMore"], true);
}

/* ---------------- 工作簿 / 工作表 ---------------- */

#[tokio::test]
async fn workbook_commands() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "get_sheet" => {
                json!({ "sheetId": "s1", "lastNonEmptyRow": 2, "lastNonEmptyColumn": 27, "nonEmptyRangeA1": "x" })
            }
            _ => json!({ "success": true }),
        })
    });
    assert!(b.sheet().create_spreadsheet("预算", Some("F1"), None).await.ok);
    expect(
        &c,
        "sheet",
        "create_workspace_sheet",
        json!({ "name": "预算", "folderId": "F1" }),
    );
    assert!(b.sheet().list_sheets_atomic("n").await.ok);
    expect(&c, "sheet", "get_all_sheets", json!({ "nodeId": "n" }));

    let r = b
        .sheet().get_sheet_info(SheetInfoOptions {
            node: "n".into(),
            sheet_id: Some("s1".into()),
            include: vec!["groups,frozen".into()],
        })
        .await;
    expect(
        &c,
        "sheet",
        "get_sheet",
        json!({ "nodeId": "n", "sheetId": "s1", "include": ["groups", "frozen"] }),
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["nonEmptyRange"],
        json!({ "range": "A1:AB3", "lastCell": "AB3", "lastRow": 3, "lastColumn": "AB" })
    );
    assert!(d.get("lastNonEmptyRow").is_none() && d.get("nonEmptyRangeA1").is_none());

    assert!(b.sheet().create_sheet("n", "新表").await.ok);
    expect(
        &c,
        "sheet",
        "create_sheet",
        json!({ "name": "新表", "nodeId": "n" }),
    );

    let r = b
        .sheet().update_sheet(SheetUpdateOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            name: Some("改名".into()),
            frozen_row_count: Some(1),
            tab_color: Some("".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "update_sheet",
        json!({ "sheetId": "s1", "title": "改名", "frozenRowCount": 1, "tabColor": "", "nodeId": "n" }),
    );
    assert!(
        !b.sheet().update_sheet(SheetUpdateOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.sheet().update_sheet(SheetUpdateOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            index: Some(-1),
            ..Default::default()
        })
        .await
        .ok
    );

    assert!(b.sheet().copy_sheet("n", "s1", Some("副本"), Some(2)).await.ok);
    expect(
        &c,
        "sheet",
        "copy_sheet",
        json!({ "nodeId": "n", "sheetId": "s1", "title": "副本", "index": 2 }),
    );
    assert!(b.sheet().delete_sheet("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_sheet",
        json!({ "sheetId": "s1", "nodeId": "n" }),
    );
    assert!(b.sheet().show_gridline("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "set_gridline_visibility",
        json!({ "sheetId": "s1", "visibility": "visible", "nodeId": "n" }),
    );
    assert!(b.sheet().hide_gridline("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "set_gridline_visibility",
        json!({ "sheetId": "s1", "visibility": "hidden", "nodeId": "n" }),
    );
}

/* ---------------- 区域 ---------------- */

#[tokio::test]
async fn range_commands() {
    let (b, c) = ok_bot();
    let values = r#"[[{"type":"text","text":"a"},{}],[{"type":"richText","texts":[{"type":"link","text":"x","link":"https://x"}]},{"cellStyles":{"fontWeight":"bold"}}]]"#;
    assert!(b.sheet().update_range("n", "s1", "A1:B2", values).await.ok);
    let (_, t, a) = last(&c);
    assert_eq!(t, "set_cell_range");
    assert_eq!(a["rangeAddress"], "A1:B2");
    assert_eq!(a["cells"][0][1], json!({}));
    let before = count(&c);
    for bad in [
        "[[null]]",
        "[[1]]",
        r#"[[{"type":"number"}]]"#,
        r#"[[{"type":"richText","texts":[]}]]"#,
    ] {
        assert!(
            !b.sheet().update_range("n", "s1", "A1", bad).await.ok,
            "{bad}"
        );
    }
    assert_eq!(count(&c), before, "校验失败不发请求");

    assert!(
        b.sheet().clear_range("n", "s1", "A1:B3", Some("all"))
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "clear_range",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A1:B3", "type": "all" }),
    );
    assert!(
        b.sheet().sort_range(
            "n",
            "s1",
            "A1:D10",
            r#"[{"column":"A","ascending":true}]"#,
            true
        )
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "sort_range",
        json!({ "sheetId": "s1", "range": "A1:D10", "sortKeys": [{ "column": "A", "ascending": true }], "hasHeader": true, "nodeId": "n" }),
    );
    assert!(!b.sheet().sort_range("n", "s1", "A1", "[1]", false).await.ok);
    assert!(
        b.sheet().fill_range("n", "s1", "A1:A5", "A6:A20", Some("copy"))
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "fill_range",
        json!({ "nodeId": "n", "sheetId": "s1", "sourceRange": "A1:A5", "destinationRange": "A6:A20", "fillType": "copy" }),
    );

    let t = SheetRangeTransferOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        source_range: "A1:C5".into(),
        target_range: "D1".into(),
        target_sheet_id: Some("s2".into()),
        paste_type: Some("values".into()),
    };
    assert!(b.sheet().copy_range(t.clone()).await.ok);
    expect(
        &c,
        "sheet",
        "copy_range",
        json!({ "nodeId": "n", "sheetId": "s1", "sourceRange": "A1:C5", "destinationRange": "D1", "targetSheetId": "s2", "pasteType": "values" }),
    );
    assert!(b.sheet().move_range(t).await.ok);
    expect(
        &c,
        "sheet",
        "move_range",
        json!({ "sheetId": "s1", "sourceRange": "A1:C5", "destinationRange": "D1", "targetSheetId": "s2", "nodeId": "n" }),
    );
}

#[tokio::test]
async fn style_commands() {
    let dir = cwd("style");
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir.clone(),
            ..Default::default()
        },
        |_, _| Ok(json!({ "success": true })),
    );
    let style = SheetStyle {
        bg_color: Some("#FF0000".into()),
        font_line: Some("underline".into()),
        border_styles_json: Some(r#"{"top":{"style":"solid"}}"#.into()),
        ..Default::default()
    };
    let r = b
        .sheet().set_range_style(SheetSetStyleOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            range: "A1:B1".into(),
            style: style.clone(),
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = last(&c);
    assert_eq!(t, "set_cell_range");
    assert_eq!(
        a["cells"],
        json!([[
            { "cellStyles": { "backgroundColor": "#FF0000", "textUnderline": true, "textLineThrough": false }, "borderStyles": { "top": { "style": "solid" } } },
            { "cellStyles": { "backgroundColor": "#FF0000", "textUnderline": true, "textLineThrough": false }, "borderStyles": { "top": { "style": "solid" } } }
        ]])
    );
    let bad = SheetStyle {
        h_align: Some("middle".into()),
        ..Default::default()
    };
    assert!(
        !b.sheet().set_range_style(SheetSetStyleOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            range: "A1".into(),
            style: bad
        })
        .await
        .ok
    );
    let grid = SheetStyle {
        font_sizes_json: Some("[[12,0]]".into()),
        ..Default::default()
    };
    assert!(
        b.sheet().set_range_style(SheetSetStyleOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            range: "A1:B1".into(),
            style: grid
        })
        .await
        .ok
    );
    assert_eq!(
        last(&c).2["cells"],
        json!([[{ "cellStyles": { "fontSize": 12 } }, {}]])
    );

    let r = b
        .sheet().batch_set_range_styles(SheetBatchSetStyleOptions {
            node: "n".into(),
            ranges: Some(r#"["Sheet1!A1:A2","Sheet2!B1"]"#.into()),
            style,
            continue_on_error: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = last(&c);
    assert_eq!(t, "batch_update");
    assert_eq!(a["continueOnError"], true);
    let ops = ops_of(&c);
    assert_eq!(ops[1]["toolName"], "set_cell_range");
    assert_eq!(ops[1]["input"]["sheetId"], "Sheet2");
    assert_eq!(ops[0]["input"]["cells"].as_array().unwrap().len(), 2);

    std::fs::write(
        dir.join("batch.json"),
        r#"[{"sheetId":"s1","range":"A1","fontWeight":"bold"}]"#,
    )
    .unwrap();
    let r = b
        .sheet().batch_set_range_styles(SheetBatchSetStyleOptions {
            node: "n".into(),
            batch: Some("batch.json".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        ops_of(&c)[0]["input"]["cells"],
        json!([[{ "cellStyles": { "fontWeight": "bold" } }]])
    );
    let r = b
        .sheet().batch_set_range_styles(SheetBatchSetStyleOptions {
            node: "n".into(),
            batch: Some("batch.json".into()),
            style: SheetStyle {
                bg_color: Some("#000".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .await;
    assert!(!r.ok, "--batch 模式不能再给样式参数");
    assert!(
        !b.sheet().batch_set_range_styles(SheetBatchSetStyleOptions {
            node: "n".into(),
            ranges: Some(r#"["A1"]"#.into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn batch_update_and_batch_clear() {
    let (b, c) = ok_bot();
    let ops = r#"[
        {"toolName":"range clear","input":{"sheet-id":"s1","range":"A1:B2"}},
        {"toolName":"delete-dimension","input":{"sheet-id":"s1","dimension":"columns","position":"Sheet2!C","length":2}},
        {"toolName":"update","input":{"sheet-id":"s1","name":"改名"}},
        {"toolName":"cond-format create","input":{"sheet-id":"s1","ranges":["A1:A9"],"condition":{"numberCondition":{"operator":"greater","value1":"80"}}}},
        {"toolName":"replace","input":{"sheet-id":"s1","find":"a","replacement":""}}
    ]"#;
    let r = b.sheet().batch_update("n", ops, false).await;
    assert!(r.ok, "{r:?}");
    let a = last(&c).2;
    assert_eq!(a["nodeId"], "n");
    assert!(a.get("continueOnError").is_none());
    let t = ops_of(&c);
    assert_eq!(
        t[0],
        json!({ "toolName": "clear_range", "input": { "sheetId": "s1", "range": "A1:B2", "type": "content" } })
    );
    assert_eq!(
        t[1],
        json!({ "toolName": "delete_dimension", "input": { "sheetId": "Sheet2", "dimension": "COLUMNS", "startIndex": 2, "count": 2 } })
    );
    assert_eq!(
        t[2],
        json!({ "toolName": "update_sheet", "input": { "sheetId": "s1", "title": "改名" } })
    );
    assert_eq!(t[3]["input"]["numberCondition"]["operator"], "greater");
    assert_eq!(
        t[4]["input"],
        json!({ "sheetId": "s1", "text": "a", "replaceText": "", "matchCase": false, "matchEntireCell": false, "useRegExp": false, "matchFormulaText": false, "includeHidden": false })
    );

    let before = count(&c);
    for bad in [
        r#"[]"#,
        r#"[{"toolName":"nope","input":{}}]"#,
        r#"[{"toolName":"update","input":{"sheet-id":"s1","index":1,"name":"x"}}]"#,
        r#"[{"toolName":"range sort","input":{"sheet_id":"s1"}}]"#,
        r#"[{"toolName":"create-float-image","input":{"file":"a.png"}}]"#,
    ] {
        let r = b.sheet().batch_update("n", bad, false).await;
        assert!(!r.ok, "{bad}");
    }
    assert_eq!(count(&c), before);
    let r = b
        .sheet().batch_update(
            "n",
            r#"[{"toolName":"range sort","input":{"sheet_id":"s1"}}]"#,
            false,
        )
        .await;
    assert!(r.error.unwrap().contains("拼写不符合契约"));

    assert!(
        b.sheet().batch_clear_ranges("n", r#"["Sheet1!A1:B3"," Sheet2 ! C1 "]"#, None)
            .await
            .ok
    );
    assert_eq!(
        ops_of(&c),
        json!([
            { "toolName": "clear_range", "input": { "sheetId": "Sheet1", "range": "A1:B3", "type": "content" } },
            { "toolName": "clear_range", "input": { "sheetId": "Sheet2", "range": "C1", "type": "content" } }
        ])
    );
    assert!(!b.sheet().batch_clear_ranges("n", r#"["A1"]"#, None).await.ok);
}

/* ---------------- 数据 ---------------- */

#[tokio::test]
async fn data_commands() {
    let dir = cwd("data");
    std::fs::write(dir.join("a.csv"), "\u{feff}a,b\r\n1,2\r\n").unwrap();
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir,
            ..Default::default()
        },
        |_, _| Ok(json!({ "success": true })),
    );
    assert!(
        b.sheet().find_cells(SheetFindOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            query: "张".into(),
            use_regexp: true,
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "find_cells",
        json!({ "nodeId": "n", "sheetId": "s1", "text": "张", "matchCase": true, "matchEntireCell": false, "useRegExp": true, "matchFormulaText": false, "includeHidden": false }),
    );
    assert!(
        b.sheet().replace_text(SheetReplaceOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            find: "a".into(),
            replacement: "b".into(),
            range: Some("A1:D9".into()),
            match_case: true,
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "replace_all",
        json!({ "sheetId": "s1", "text": "a", "replaceText": "b", "range": "A1:D9", "matchCase": true, "matchEntireCell": false, "useRegExp": false, "matchFormulaText": false, "includeHidden": false, "nodeId": "n" }),
    );
    assert!(b.sheet().append_rows("n", "s1", r#"[["x",1]]"#).await.ok);
    expect(
        &c,
        "sheet",
        "append_rows",
        json!({ "nodeId": "n", "sheetId": "s1", "values": [["x", 1]] }),
    );
    let r = b
        .sheet().put_csv(SheetCsvPutOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            csv: "@a.csv".into(),
            start_cell: "A1".into(),
            auto_convert: Some(false),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "set_range_from_csv",
        json!({ "nodeId": "n", "sheetId": "s1", "csv": "a,b\n1,2\n", "startCell": "A1", "autoConvert": false }),
    );
    assert!(
        !b.sheet().put_csv(SheetCsvPutOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            csv: "-".into(),
            start_cell: "A1".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        b.sheet().get_csv(SheetCsvGetOptions {
            node: "n".into(),
            range: Some("A1:B2".into()),
            max_chars: Some(100),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "get_range_as_csv",
        json!({ "nodeId": "n", "range": "A1:B2", "maxChars": 100 }),
    );
}

/* ---------------- 行列 / 合并 / 下拉 ---------------- */

#[tokio::test]
async fn dimension_commands() {
    let (b, c) = ok_bot();
    assert!(
        b.sheet().insert_dimension("n", "s1", "ROWS", "3", "2")
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "insert_dimension",
        json!({ "sheetId": "s1", "dimension": "ROWS", "position": "3", "length": 2, "nodeId": "n" }),
    );
    assert!(
        !b.sheet().insert_dimension("n", "s1", "ROWS", "3", "5001")
            .await
            .ok
    );
    assert!(
        !b.sheet().insert_dimension("n", "s1", "rows", "3", "1")
            .await
            .ok
    );
    assert!(
        b.sheet().move_dimension(SheetMoveDimensionOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            dimension: "COLUMN".into(),
            start_index: "A".into(),
            end_index: "B".into(),
            destination_index: "E".into()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "move_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "dimension": "COLUMNS", "startIndex": "A", "endIndex": "B", "destinationIndex": "E" }),
    );
    assert!(b.sheet().add_dimension("n", "s1", "COLUMNS", 3).await.ok);
    expect(
        &c,
        "sheet",
        "add_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "dimension": "COLUMNS", "length": 3 }),
    );
    assert!(b.sheet().merge_cells("n", "s1", "A1:B2", None).await.ok);
    expect(
        &c,
        "sheet",
        "merge_cells",
        json!({ "nodeId": "n", "sheetId": "s1", "rangeAddress": "A1:B2" }),
    );
    assert!(b.sheet().unmerge_cells("n", "s1", "A1:B2").await.ok);
    expect(
        &c,
        "sheet",
        "unmerge_range",
        json!({ "nodeId": "n", "sheetId": "s1", "rangeAddress": "A1:B2" }),
    );
    assert!(
        b.sheet().delete_dimension("n", "s1", "ROWS", "3", "1")
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "delete_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "dimension": "ROWS", "position": "3", "length": 1 }),
    );

    let u = SheetUpdateDimensionOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        dimension: "ROWS".into(),
        start_index: "3".into(),
        length: "2".into(),
        ..Default::default()
    };
    assert!(
        !b.sheet().update_dimension(u.clone()).await.ok,
        "hidden / pixel-size 至少一个"
    );
    assert!(
        b.sheet().update_dimension(SheetUpdateDimensionOptions {
            size_type: Some("Auto".into()),
            ..u.clone()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "update_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "dimension": "ROWS", "startIndex": "3", "length": 2, "sizeType": "auto" }),
    );
    assert!(
        b.sheet().update_dimension(SheetUpdateDimensionOptions {
            pixel_size: Some(30),
            hidden: Some(false),
            ..u.clone()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "update_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "dimension": "ROWS", "startIndex": "3", "length": 2, "hidden": false, "pixelSize": 30 }),
    );
    assert!(
        !b.sheet().update_dimension(SheetUpdateDimensionOptions {
            dimension: "COLUMNS".into(),
            size_type: Some("auto".into()),
            ..u
        })
        .await
        .ok
    );

    assert!(b.sheet().group_dimension("n", "s1", "3:7", None).await.ok);
    expect(
        &c,
        "sheet",
        "group_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "3:7", "groupState": "expand" }),
    );
    assert!(
        !b.sheet().group_dimension("n", "s1", "3:7", Some("open"))
            .await
            .ok
    );
    assert!(b.sheet().ungroup_dimension("n", "s1", "C:F").await.ok);
    expect(
        &c,
        "sheet",
        "ungroup_dimension",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "C:F" }),
    );

    let d = SheetSetDropdownOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        range: "A2:A9".into(),
        options: Some(r##"[{"value":"是"},{"value":"否","color":"#f00"}]"##.into()),
        multi_select: true,
        ..Default::default()
    };
    assert!(b.sheet().set_dropdown(d.clone()).await.ok);
    expect(
        &c,
        "sheet",
        "set_dropdown_lists",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A2:A9", "options": [{ "value": "是" }, { "value": "否", "color": "#f00" }], "enableMultiSelect": true }),
    );
    let src = SheetSetDropdownOptions {
        options: None,
        source_sheet_id: Some("s2".into()),
        source_range: Some("T1:T3".into()),
        multi_select: false,
        ..d.clone()
    };
    assert!(b.sheet().set_dropdown(src).await.ok);
    expect(
        &c,
        "sheet",
        "set_dropdown_lists",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A2:A9", "sourceRange": { "sheetId": "s2", "a1Notation": "T1:T3" } }),
    );
    assert!(
        !b.sheet().set_dropdown(SheetSetDropdownOptions {
            options: Some(r#"[{"value":"a,b"}]"#.into()),
            ..d.clone()
        })
        .await
        .ok
    );
    assert!(
        !b.sheet().set_dropdown(SheetSetDropdownOptions {
            options: None,
            source_sheet_id: Some("s2".into()),
            source_range: Some("s2!T1".into()),
            ..d
        })
        .await
        .ok
    );
    assert!(b.sheet().get_dropdown("n", "s1", "A1:A9").await.ok);
    expect(
        &c,
        "sheet",
        "get_dropdown_lists",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A1:A9" }),
    );
    assert!(b.sheet().delete_dropdown("n", "s1", "A1:A9").await.ok);
    expect(
        &c,
        "sheet",
        "delete_dropdown_lists",
        json!({ "nodeId": "n", "sheetId": "s1", "range": "A1:A9" }),
    );
}

/* ---------------- 浮动图片 / 附件 ---------------- */

#[tokio::test]
async fn float_image_and_media() {
    let dir = cwd("media");
    std::fs::write(dir.join("a.png"), b"\x89PNG....").unwrap();
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir.clone(),
            ..Default::default()
        },
        |tool, _| {
            Ok(match tool {
                // 不可信的上传地址（非 HTTPS）：在 PUT 之前失败
                "get_doc_attachment_upload_info" => {
                    json!({ "result": { "uploadUrl": "http://example.com/u", "resourceId": "R1", "resourceUrl": "/core/api/resources/R1" } })
                }
                _ => json!({ "success": true }),
            })
        },
    );
    let o = SheetCreateFloatImageOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        range: "B3".into(),
        src: Some("/r/1".into()),
        width: 100,
        height: 80,
        offset_x: Some(5),
        ..Default::default()
    };
    assert!(b.sheet().create_float_image(o.clone()).await.ok);
    expect(
        &c,
        "sheet",
        "create_float_image",
        json!({ "sheetId": "s1", "src": "/r/1", "range": "B3", "width": 100, "height": 80, "offsetX": 5, "nodeId": "n" }),
    );
    assert!(
        !b.sheet().create_float_image(SheetCreateFloatImageOptions {
            file: Some("a.png".into()),
            ..o.clone()
        })
        .await
        .ok,
        "file 与 src 二选一"
    );
    let r = b
        .sheet().create_float_image(SheetCreateFloatImageOptions {
            src: None,
            file: Some("a.png".into()),
            ..o.clone()
        })
        .await;
    assert!(!r.ok);
    expect(
        &c,
        "doc",
        "get_doc_attachment_upload_info",
        json!({ "nodeId": "n", "fileName": "a.png", "fileSize": 8.0, "mimeType": "image/png" }),
    );

    assert!(b.sheet().get_float_image("n", "s1", "f1").await.ok);
    expect(
        &c,
        "sheet",
        "get_float_image",
        json!({ "nodeId": "n", "sheetId": "s1", "floatImageId": "f1" }),
    );
    assert!(b.sheet().list_float_images("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "list_float_images",
        json!({ "nodeId": "n", "sheetId": "s1" }),
    );
    let u = SheetUpdateFloatImageOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        float_image_id: "f1".into(),
        width: Some(50),
        ..Default::default()
    };
    assert!(b.sheet().update_float_image(u.clone()).await.ok);
    expect(
        &c,
        "sheet",
        "update_float_image",
        json!({ "sheetId": "s1", "floatImageId": "f1", "width": 50, "nodeId": "n" }),
    );
    assert!(
        !b.sheet().update_float_image(SheetUpdateFloatImageOptions {
            width: None,
            ..u.clone()
        })
        .await
        .ok
    );
    assert!(b.sheet().delete_float_image("n", "s1", "f1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_float_image",
        json!({ "nodeId": "n", "sheetId": "s1", "floatImageId": "f1" }),
    );

    // media-upload：凭证缺 resourceId → 失败；参数按 dws 透传
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir.clone(),
            ..Default::default()
        },
        |_, _| Ok(json!({ "uploadUrl": "https://oss/u" })),
    );
    let r = b.sheet().upload_media("n", "a.png", Some("截图"), None).await;
    assert!(!r.ok);
    expect(
        &c,
        "doc",
        "get_doc_attachment_upload_info",
        json!({ "nodeId": "n", "fileName": "截图.png", "fileSize": 8.0, "mimeType": "image/png" }),
    );
    let r = b
        .sheet().write_image(SheetWriteImageOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            range: "A1".into(),
            file: "a.png".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(last(&c).1, "get_doc_attachment_upload_info");
    assert!(
        !b.sheet().upload_media("n", "../x.png", None, None).await.ok,
        "不能越出 cwd"
    );

    // dry_run：不调用任何工具
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir,
            dry_run: true,
            ..Default::default()
        },
        |_, _| Ok(json!({})),
    );
    let r = b
        .sheet().create_float_image(SheetCreateFloatImageOptions {
            src: None,
            file: Some("a.png".into()),
            ..o
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["src"], "<resourceUrl-after-upload>");
    assert!(b.sheet().upload_media("n", "a.png", None, None).await.dry_run);
    assert!(
        b.sheet().write_image(SheetWriteImageOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            range: "A1".into(),
            file: "a.png".into(),
            width: Some(9),
            ..Default::default()
        })
        .await
        .dry_run
    );
    assert_eq!(count(&c), 0);
}

/* ---------------- 图表 / 透视表 / 条件格式 ---------------- */

#[tokio::test]
async fn chart_pivot_cond_format() {
    let dir = cwd("chart");
    std::fs::write(
        dir.join("pivot.json"),
        r#"{"values":[{"field":"金额","summarize_by":" SUM "}],"rows":[{"field":"部门"}]}"#,
    )
    .unwrap();
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir,
            ..Default::default()
        },
        |_, _| Ok(json!({ "success": true })),
    );
    let props = r#"{"position":{"row":0,"col":0},"dimensions":{"width":400,"height":300},"chart":{"type":"columnStacked","series":[{"value":["A1:A5"]}]}}"#;
    assert!(b.sheet().list_charts("n", "s1", Some("c1")).await.ok);
    expect(
        &c,
        "sheet",
        "list_float_charts",
        json!({ "nodeId": "n", "sheetId": "s1", "floatChartId": "c1" }),
    );
    assert!(b.sheet().create_chart("n", "s1", props).await.ok);
    assert_eq!(last(&c).1, "create_float_chart");
    assert_eq!(last(&c).2["properties"]["chart"]["type"], "columnStacked");
    assert!(b.sheet().update_chart("n", "s1", "c1", props).await.ok);
    assert_eq!(last(&c).2["floatChartId"], "c1");
    assert!(
        !b.sheet().create_chart(
            "n",
            "s1",
            r#"{"position":{"row":0,"col":0},"dimensions":{"width":0,"height":1},"chart":{}}"#
        )
        .await
        .ok
    );
    assert!(
        !b.sheet().create_chart("n", "s1", &props.replace("columnStacked", "gantt"))
            .await
            .ok
    );
    assert!(b.sheet().delete_chart("n", "s1", "c1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_float_chart",
        json!({ "sheetId": "s1", "floatChartId": "c1", "nodeId": "n" }),
    );

    assert!(b.sheet().list_pivot_tables("n", "s1", None).await.ok);
    expect(
        &c,
        "sheet",
        "list_pivot_tables",
        json!({ "nodeId": "n", "sheetId": "s1" }),
    );
    let r = b
        .sheet().create_pivot_table(SheetPivotCreateOptions {
            node: "n".into(),
            source: "Sheet1!A1:D9".into(),
            properties: "@pivot.json".into(),
            target_position: Some("A1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "create_pivot_table",
        json!({ "nodeId": "n", "source": "Sheet1!A1:D9",
        "properties": { "values": [{ "field": "金额", "summarize_by": "sum" }], "rows": [{ "field": "部门" }] }, "targetPosition": "A1" }),
    );
    assert!(
        !b.sheet().create_pivot_table(SheetPivotCreateOptions {
            node: "n".into(),
            source: "S!A1".into(),
            properties: r#"{"rows":[]}"#.into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        b.sheet().update_pivot_table("n", "s1", "p1", r#"{"rows":[{"field":"x"}]}"#)
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "update_pivot_table",
        json!({ "nodeId": "n", "sheetId": "s1", "pivotTableId": "p1", "properties": { "rows": [{ "field": "x" }] } }),
    );
    assert!(b.sheet().delete_pivot_table("n", "s1", "p1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_pivot_table",
        json!({ "sheetId": "s1", "pivotTableId": "p1", "nodeId": "n" }),
    );

    assert!(b.sheet().list_cond_formats("n", "s1", Some("r1")).await.ok);
    expect(
        &c,
        "sheet",
        "get_cond_format",
        json!({ "nodeId": "n", "sheetId": "s1", "ruleId": "r1" }),
    );
    let cf = SheetCondFormatOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        ranges: Some(r#"["A1:E10"]"#.into()),
        condition: Some(r#"{"textCondition":{"operator":"contains","value":"x"}}"#.into()),
        cell_style: Some(r#"{"bold":true}"#.into()),
        ..Default::default()
    };
    assert!(b.sheet().create_cond_format(cf.clone()).await.ok);
    expect(
        &c,
        "sheet",
        "create_cond_format",
        json!({ "sheetId": "s1", "ranges": ["A1:E10"], "textCondition": { "operator": "contains", "value": "x" }, "cellStyle": { "bold": true }, "nodeId": "n" }),
    );
    assert!(
        !b.sheet().create_cond_format(SheetCondFormatOptions {
            condition: Some(r#"{"fooCondition":{}}"#.into()),
            ..cf.clone()
        })
        .await
        .ok
    );
    let up = SheetCondFormatOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        rule_id: Some("r1".into()),
        data_bar_style: Some(r#"{"isGradient":true}"#.into()),
        ..Default::default()
    };
    assert!(b.sheet().update_cond_format(up).await.ok);
    expect(
        &c,
        "sheet",
        "update_cond_format",
        json!({ "sheetId": "s1", "ruleId": "r1", "dataBarStyle": { "isGradient": true }, "nodeId": "n" }),
    );
    assert!(
        !b.sheet().update_cond_format(SheetCondFormatOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            rule_id: Some("r1".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(b.sheet().delete_cond_format("n", "s1", "r1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_cond_format",
        json!({ "sheetId": "s1", "ruleId": "r1", "nodeId": "n" }),
    );
}

/* ---------------- 筛选 / 筛选视图 ---------------- */

#[tokio::test]
async fn filter_and_filter_view() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "get_filter_views" => {
                json!({ "result": { "filterViews": [{ "id": "fv1", "name": "我的", "criteria": { "2": { "type": "values" } } }, { "filterViewId": "fv2" }] } })
            }
            _ => json!({ "success": true }),
        })
    });
    assert!(b.sheet().get_filter("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "get_filter",
        json!({ "nodeId": "n", "sheetId": "s1" }),
    );
    assert!(
        b.sheet().create_filter("n", "s1", "A1:E10", Some(r#"[{"column":0}]"#))
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "create_filter",
        json!({ "sheetId": "s1", "range": "A1:E10", "criteria": [{ "column": 0 }], "nodeId": "n" }),
    );
    assert!(b.sheet().delete_filter("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_filter",
        json!({ "sheetId": "s1", "nodeId": "n" }),
    );
    assert!(b.sheet().update_filter("n", "s1", "[]").await.ok);
    expect(
        &c,
        "sheet",
        "update_filter",
        json!({ "sheetId": "s1", "criteria": [], "nodeId": "n" }),
    );
    assert!(b.sheet().clear_filter_criteria("n", "s1", 2).await.ok);
    expect(
        &c,
        "sheet",
        "clear_filter_criteria",
        json!({ "nodeId": "n", "sheetId": "s1", "column": 2 }),
    );
    assert!(b.sheet().sort_by_filter("n", "s1", 1, None).await.ok);
    expect(
        &c,
        "sheet",
        "sort_filter",
        json!({ "nodeId": "n", "sheetId": "s1", "field": { "column": 1, "ascending": true } }),
    );

    assert!(b.sheet().list_filter_views("n", "s1").await.ok);
    expect(
        &c,
        "sheet",
        "get_filter_views",
        json!({ "nodeId": "n", "sheetId": "s1" }),
    );
    let fv = SheetFilterViewOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        name: Some("视图".into()),
        range: Some("A1:E10".into()),
        ..Default::default()
    };
    assert!(b.sheet().create_filter_view(fv).await.ok);
    expect(
        &c,
        "sheet",
        "create_filter_view",
        json!({ "sheetId": "s1", "name": "视图", "range": "A1:E10", "nodeId": "n" }),
    );
    let up = SheetFilterViewOptions {
        node: "n".into(),
        sheet_id: "s1".into(),
        filter_view_id: Some("fv1".into()),
        criteria: Some("[]".into()),
        ..Default::default()
    };
    assert!(b.sheet().update_filter_view(up).await.ok);
    expect(
        &c,
        "sheet",
        "update_filter_view",
        json!({ "sheetId": "s1", "filterViewId": "fv1", "criteria": [], "nodeId": "n" }),
    );
    assert!(
        !b.sheet().update_filter_view(SheetFilterViewOptions {
            node: "n".into(),
            sheet_id: "s1".into(),
            filter_view_id: Some("fv1".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(b.sheet().delete_filter_view("n", "s1", "fv1").await.ok);
    expect(
        &c,
        "sheet",
        "delete_filter_view",
        json!({ "sheetId": "s1", "filterViewId": "fv1", "nodeId": "n" }),
    );
    assert!(
        b.sheet().update_filter_view_criteria("n", "s1", "fv1", 2, r#"{"type":"values"}"#)
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "set_filter_view_criteria",
        json!({ "nodeId": "n", "sheetId": "s1", "filterViewId": "fv1", "column": 2, "filterCriteria": { "type": "values" } }),
    );
    assert!(
        !b.sheet().update_filter_view_criteria("n", "s1", "fv1", -1, "{}")
            .await
            .ok
    );
    assert!(
        b.sheet().delete_filter_view_criteria("n", "s1", "fv1", 2)
            .await
            .ok
    );
    expect(
        &c,
        "sheet",
        "clear_filter_view_criteria",
        json!({ "nodeId": "n", "sheetId": "s1", "filterViewId": "fv1", "column": 2 }),
    );

    assert_eq!(
        b.sheet().get_filter_view("n", "s1", "fv2")
            .await
            .data
            .unwrap(),
        json!({ "filterViewId": "fv2" })
    );
    assert_eq!(
        b.sheet().list_filter_view_criteria("n", "s1", "fv1")
            .await
            .data
            .unwrap(),
        json!({ "2": { "type": "values" } })
    );
    assert_eq!(
        b.sheet().list_filter_view_criteria("n", "s1", "fv2")
            .await
            .data
            .unwrap(),
        json!({})
    );
    assert_eq!(
        b.sheet().get_filter_view_criteria("n", "s1", "fv1", 2)
            .await
            .data
            .unwrap(),
        json!({ "type": "values" })
    );
    assert!(
        !b.sheet().get_filter_view_criteria("n", "s1", "fv1", 3)
            .await
            .ok
    );
    assert!(!b.sheet().get_filter_view("n", "s1", "nope").await.ok);
    expect(
        &c,
        "sheet",
        "get_filter_views",
        json!({ "nodeId": "n", "sheetId": "s1" }),
    );
}

/* ---------------- 评论 ---------------- */

#[tokio::test]
async fn comments() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "list_replies" => {
                json!({ "result": { "scope": "DIRECT", "complete": false, "nextPageToken": "t2", "scannedCount": 3, "stopReason": "PAGE_SIZE",
                "replyList": [{ "commentKey": "k2", "replyToCommentKey": "k1", "isEmoji": false, "content": "好", "secret": 1 }] } })
            }
            _ => json!({ "success": true }),
        })
    });
    assert!(
        b.sheet().list_comments(SheetCommentListOptions {
            node: "n".into(),
            limit: Some(20),
            resolve_status: Some("unresolved".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "doc-comment",
        "list_sheet_comments",
        json!({ "nodeId": "n", "pageSize": 20, "resolveStatus": "unresolved" }),
    );
    assert!(
        b.sheet().create_comment("n", "s1", "B2", "请核对", Some("u1, u2"))
            .await
            .ok
    );
    expect(
        &c,
        "doc-comment",
        "create_sheet_comment",
        json!({ "nodeId": "n", "content": "请核对", "sheetId": "s1", "range": "B2", "mentionedUserIds": ["u1", "u2"] }),
    );
    assert!(b.sheet().reply_comment("n", "k1", "赞", true, None).await.ok);
    expect(
        &c,
        "doc-comment",
        "reply_comment",
        json!({ "nodeId": "n", "content": "赞", "replyCommentKey": "k1", "emoji": true }),
    );
    assert!(!b.sheet().reply_comment("n", "k1", "👍", true, None).await.ok);
    assert!(b.sheet().update_comment("n", "k1", "改").await.ok);
    expect(
        &c,
        "doc-comment",
        "update_comment",
        json!({ "nodeId": "n", "commentKey": "k1", "content": "改" }),
    );
    assert!(b.sheet().delete_comment("n", "k1").await.ok);
    expect(
        &c,
        "doc-comment",
        "delete_comment",
        json!({ "nodeId": "n", "commentKey": "k1" }),
    );
    assert!(
        b.sheet().batch_get_comments("n", &["global:k1".into(), " t1 : k2 ".into()])
            .await
            .ok
    );
    expect(
        &c,
        "doc-comment",
        "batch_query_comments",
        json!({ "nodeId": "n", "comments": [{ "topicId": "global", "commentKey": "k1" }, { "topicId": "t1", "commentKey": "k2" }] }),
    );
    assert!(!b.sheet().batch_get_comments("n", &["k1".into()]).await.ok);
    assert!(b.sheet().resolve_comment("n", "k1").await.ok);
    expect(
        &c,
        "doc-comment",
        "resolve_comment",
        json!({ "nodeId": "n", "commentKey": "k1" }),
    );
    assert!(b.sheet().restore_comment("n", "k1").await.ok);
    expect(
        &c,
        "doc-comment",
        "restore_comment",
        json!({ "nodeId": "n", "commentKey": "k1" }),
    );
    assert!(b.sheet().react_comment("n", "k1", "憨笑").await.ok);
    expect(
        &c,
        "doc-comment",
        "reply_comment",
        json!({ "nodeId": "n", "replyCommentKey": "k1", "content": "憨笑", "emoji": true }),
    );

    let r = b
        .sheet().list_comment_replies(SheetCommentListRepliesOptions {
            node: "n".into(),
            topic_id: "t1".into(),
            comment_key: "k1".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "doc-comment",
        "list_replies",
        json!({ "nodeId": "n", "topicId": "t1", "commentKey": "k1", "pageSize": 20 }),
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["replies"],
        json!([{ "commentKey": "k2", "replyToCommentKey": "k1", "isEmoji": false, "content": "好" }])
    );
    assert_eq!(
        (d["complete"].clone(), d["nextCursor"].clone()),
        (json!(false), json!("t2"))
    );
    let r = b
        .sheet().list_comment_replies(SheetCommentListRepliesOptions {
            node: "n".into(),
            topic_id: "t1".into(),
            comment_key: "k1".into(),
            page_token: Some("t2".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("CONTENT_TRUNCATED"),
        "游标未前进"
    );
    assert!(
        !b.sheet().list_comment_replies(SheetCommentListRepliesOptions {
            node: "n".into(),
            topic_id: "t".into(),
            comment_key: "k".into(),
            page_size: Some(51),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ---------------- 模板 / table / 版本 / 公式 ---------------- */

#[tokio::test]
async fn template_table_version_formula() {
    let dir = cwd("misc");
    std::fs::write(
        dir.join("t.json"),
        r#"{"name":"S1","columns":["a"],"data":[[1]]}"#,
    )
    .unwrap();
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir,
            ..Default::default()
        },
        |tool, _| {
            Ok(match tool {
                "verify_formula" => {
                    json!({ "result": { "status": "errors_found", "totalErrors": 2 } })
                }
                _ => json!({ "success": true }),
            })
        },
    );
    assert!(
        b.sheet().list_templates(SheetTemplateListOptions {
            source: Some("PUBLIC".into()),
            limit: Some(5),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "list_sheet_templates",
        json!({ "templateSource": "PUBLIC", "maxResults": 5 }),
    );
    assert!(
        b.sheet().search_templates(SheetTemplateListOptions {
            query: Some("周报".into()),
            cursor: Some("c".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "search_sheet_templates",
        json!({ "searchName": "周报", "nextCursor": "c" }),
    );
    assert!(
        !b.sheet().search_templates(SheetTemplateListOptions::default())
            .await
            .ok
    );
    assert!(
        b.sheet().apply_template(SheetTemplateApplyOptions {
            template_id: "tp1".into(),
            name: Some("新".into()),
            workspace: Some("w".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "apply_sheet_template",
        json!({ "templateId": "tp1", "name": "新", "workspaceId": "w" }),
    );

    assert!(
        b.sheet().get_table(SheetTableGetOptions {
            node: "n".into(),
            range: Some("Sheet1!A1:D9".into()),
            no_header: Some(true),
            ..Default::default()
        })
        .await
        .ok
    );
    expect(
        &c,
        "sheet",
        "table_get",
        json!({ "nodeId": "n", "range": "Sheet1!A1:D9", "noHeader": true }),
    );
    assert!(b.sheet().put_table("n", "@t.json").await.ok);
    expect(
        &c,
        "sheet",
        "table_put",
        json!({ "nodeId": "n", "sheets": [{ "name": "S1", "columns": ["a"], "data": [[1]] }] }),
    );
    assert!(!b.sheet().put_table("n", r#"{"sheets":[]}"#).await.ok);

    assert!(b.sheet().save_version("n").await.ok);
    expect(&c, "doc", "save_doc_version", json!({ "nodeId": "n" }));
    assert!(b.sheet().list_versions("n", Some(10), Some("c")).await.ok);
    expect(
        &c,
        "doc",
        "list_doc_versions",
        json!({ "nodeId": "n", "maxResults": 10, "nextCursor": "c" }),
    );
    assert!(b.sheet().revert_version("n", 3).await.ok);
    expect(
        &c,
        "doc",
        "revert_doc_version",
        json!({ "nodeId": "n", "version": 3 }),
    );

    let f = SheetFormulaVerifyOptions {
        node: "n".into(),
        sheet_id: Some("s1".into()),
        range: Some("A1:D9".into()),
        max_cells: Some(1000),
        ..Default::default()
    };
    let r = b.sheet().verify_formula(f.clone()).await;
    assert!(r.ok);
    expect(
        &c,
        "sheet",
        "verify_formula",
        json!({ "nodeId": "n", "targets": [{ "sheetId": "s1", "range": "A1:D9" }], "maxCells": 1000 }),
    );
    let r = b
        .sheet().verify_formula(SheetFormulaVerifyOptions {
            exit_on_error: true,
            ..f.clone()
        })
        .await;
    assert!(!r.ok && r.data.is_some());
    assert!(
        !b.sheet().verify_formula(SheetFormulaVerifyOptions {
            targets: Some("[]".into()),
            ..f
        })
        .await
        .ok
    );
}

/* ---------------- revision / changeset ---------------- */

fn changeset(start: i64, end: i64, summary_count: i64) -> Value {
    let cs: Vec<Value> = ((start + 1)..=end)
        .map(|r| json!({ "revision": r, "createTime": "t", "isSelfEdit": true, "eventType": "EDIT", "detailsStatus": "COMPLETE",
            "changes": [{ "type": "RANGE_CONTENT_SET", "targets": [{ "scope": "RANGE", "sheetId": "s1", "a1Range": "A1" }], "details": {}, "detailsStatus": "COMPLETE", "omissions": [] }] }))
        .collect();
    json!({ "success": true, "logId": "L1", "schemaVersion": 2, "changeSemantics": "FORWARD_ONLY",
        "latestRevision": end, "startRevision": start, "endRevision": end,
        "summary": { "changeCount": summary_count, "completeChangeCount": summary_count, "partialChangeCount": 0, "unsupportedChangeCount": 0,
            "containsStateReset": false, "containsIncompleteChanges": false, "affectedSheets": [{ "sheetId": "s1", "ranges": ["A1"] }] },
        "changesetsJson": Value::Array(cs).to_string() })
}

#[tokio::test]
async fn revision_and_changeset() {
    let (b, c) = bot(|tool, args| {
        Ok(match tool {
            "get_sheet_revision" => json!({ "success": true, "logId": "L1", "revision": 7 }),
            _ => {
                let s = args["startRevision"].as_i64().unwrap();
                let n = if s == 99 { 5 } else { 2 };
                changeset(s, s + 2, n)
            }
        })
    });
    let r = b.sheet().get_revision(" n ").await;
    assert!(r.ok, "{r:?}");
    expect(&c, "sheet", "get_sheet_revision", json!({ "nodeId": "n" }));
    let r = b.sheet().get_changeset("n", "5", Some("7")).await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "get_sheet_changeset",
        json!({ "nodeId": "n", "startRevision": 5, "endRevision": 7 }),
    );
    let d = r.data.unwrap();
    assert_eq!(d["changesets"].as_array().unwrap().len(), 2);
    assert!(d.get("changesetsJson").is_none());
    let r = b.sheet().get_changeset("n", "99", None).await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("invalid_tool_response"),
        "summary 与 changesets 不一致"
    );
    let r = b.sheet().get_changeset("n", "5", Some("6")).await;
    assert!(!r.ok, "响应区间与请求不一致");
    let before = count(&c);
    assert!(!b.sheet().get_changeset("n", "5", Some("26")).await.ok);
    assert!(!b.sheet().get_changeset("n", "-1", None).await.ok);
    assert_eq!(count(&c), before);

    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "logId": "", "revision": 1 })));
    assert!(!b.sheet().get_revision("n").await.ok);
}

/* ---------------- 流程：导出 / 导入 / 建表带数据 ---------------- */

#[tokio::test]
async fn export_csv_and_export() {
    let dir = cwd("export");
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir.clone(),
            ..Default::default()
        },
        |tool, args| {
            Ok(match tool {
                "get_range_as_csv" if args.get("range").is_some() => {
                    json!({ "result": { "csv": "a,b\n", "hasMore": true } })
                }
                "get_range_as_csv" => json!({ "csv": "a,b\n1,2\n", "hasMore": false }),
                "submit_export_job" => json!({ "result": { "jobId": "J1" } }),
                "query_export_job" => {
                    json!({ "status": "SUCCESS", "downloadUrl": "https://x/y.xlsx" })
                }
                _ => json!({}),
            })
        },
    );
    let r = b
        .sheet().export_csv(SheetExportCsvOptions {
            node: "n".into(),
            value_render_option: Some("RAW_VALUE".into()),
            output: Some("out.csv".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    expect(
        &c,
        "sheet",
        "get_range_as_csv",
        json!({ "nodeId": "n", "annotateRowNumbers": false, "valueRenderOption": "raw_value" }),
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("out.csv")).unwrap(),
        "a,b\n1,2\n"
    );
    let r = b
        .sheet().export_csv(SheetExportCsvOptions {
            node: "n".into(),
            range: Some("A1:Z9".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok, "截断默认报错");
    let r = b
        .sheet().export_csv(SheetExportCsvOptions {
            node: "n".into(),
            range: Some("A1:Z9".into()),
            allow_truncated: true,
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap(), json!({ "csv": "a,b\n", "hasMore": true }));

    let r = b.sheet().export_xlsx("n", None).await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    let n = v.len();
    assert_eq!(
        (v[n - 2].1.as_str(), &v[n - 2].2),
        (
            "submit_export_job",
            &json!({ "nodeId": "n", "exportFormat": "xlsx" })
        )
    );
    assert_eq!(
        (v[n - 1].1.as_str(), &v[n - 1].2),
        ("query_export_job", &json!({ "jobId": "J1" }))
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "success": true, "jobId": "J1", "downloadUrl": "https://x/y.xlsx" })
    );
}

#[tokio::test]
async fn import_and_import_get() {
    let dir = cwd("import");
    std::fs::write(dir.join("预算.xlsx"), b"PK....").unwrap();
    std::fs::write(dir.join("a.txt"), b"x").unwrap();
    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir.clone(),
            ..Default::default()
        },
        |tool, _| {
            Ok(match tool {
                "create_import_session" => json!({ "sessionId": "S1" }),
                "query_import_task" => {
                    json!({ "status": "completed", "documentUrl": "https://alidocs.dingtalk.com/i/nodes/NODE9" })
                }
                _ => json!({}),
            })
        },
    );
    let r = b
        .sheet().import_xlsx(SheetImportOptions {
            file: "预算.xlsx".into(),
            folder_token: Some("F1".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok, "缺 uploadUrl 时在上传前失败");
    expect(
        &c,
        "doc",
        "create_import_session",
        json!({ "fileName": "预算", "suffix": "xlsx", "fileSize": 6, "targetFolderId": "F1" }),
    );
    assert!(
        !b.sheet().import_xlsx(SheetImportOptions {
            file: "预算.xlsx".into(),
            ..Default::default()
        })
        .await
        .ok,
        "必须给目标位置"
    );
    assert!(
        !b.sheet().import_xlsx(SheetImportOptions {
            file: "a.txt".into(),
            workspace: Some("W".into()),
            ..Default::default()
        })
        .await
        .ok
    );

    let r = b.sheet().get_import("T1").await;
    assert!(r.ok);
    expect(&c, "doc", "query_import_task", json!({ "taskId": "T1" }));
    assert_eq!(r.data.unwrap()["nodeId"], "NODE9");

    let (b, c) = bot_opts(
        BotOptions {
            cwd: dir,
            dry_run: true,
            ..Default::default()
        },
        |_, _| Ok(json!({})),
    );
    let r = b
        .sheet().import_xlsx(SheetImportOptions {
            file: "预算.xlsx".into(),
            workspace: Some("W".into()),
            name: Some("新名".into()),
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["targetSource"], "explicit_workspace");
    assert_eq!(count(&c), 0);

    let (b, _) = bot(|_, _| Ok(json!({ "status": "failed", "message": "格式错误" })));
    let r = b.sheet().get_import("T1").await;
    assert!(!r.ok && r.error.unwrap().contains("格式错误"));
}

#[tokio::test]
async fn create_with_data_flows() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "create_workspace_sheet" => json!({ "result": { "nodeId": "N1", "url": "https://x" } }),
            "get_all_sheets" => {
                json!({ "sheets": [{ "sheetId": "s1", "name": "销售" }, { "sheetId": "s2", "name": "成本" }] })
            }
            "get_range_as_csv" => json!({ "csv": "[row=1] 张三" }),
            _ => json!({ "success": true }),
        })
    });
    let r = b
        .sheet().create_spreadsheet_with_data(SheetCreateWithDataOptions {
            name: "报表".into(),
            values: Some(r#"[["姓名","分数"],["张三",90.5]]"#.into()),
            styles: Some(r#"{"styles":[{"cell_styles":[{"range":"A1:B1","font_weight":"bold"}],"col_sizes":[{"range":"A:B","size":120}],"cell_merges":[{"range":"A3:B3"}]}]}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    let tools: Vec<&str> = v.iter().map(|x| x.1.as_str()).collect();
    assert_eq!(
        tools,
        [
            "create_workspace_sheet",
            "get_all_sheets",
            "set_range_from_csv",
            "get_range_as_csv",
            "set_cell_range",
            "update_dimension",
            "merge_cells"
        ]
    );
    assert_eq!(
        v[2].2,
        json!({ "nodeId": "N1", "sheetId": "s1", "csv": "姓名,分数\n张三,90.5\n", "startCell": "A1", "allowOverwrite": true })
    );
    assert_eq!(
        v[3].2,
        json!({ "nodeId": "N1", "sheetId": "s1", "range": "A1" })
    );
    assert_eq!(
        v[5].2,
        json!({ "nodeId": "N1", "sheetId": "s1", "dimension": "COLUMNS", "sizeType": "pixel", "pixelSize": 120, "startIndex": "A", "length": 2 })
    );
    assert_eq!(
        v[6].2,
        json!({ "nodeId": "N1", "sheetId": "s1", "rangeAddress": "A3:B3", "mergeType": "mergeAll" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["nodeId"].clone(), d["sheetId"].clone(), d["url"].clone()),
        (json!("N1"), json!("s1"), json!("https://x"))
    );
    assert_eq!(d["result"]["sheetId"], "s1");

    c.lock().unwrap().clear();
    let r = b
        .sheet().create_spreadsheet_with_data(SheetCreateWithDataOptions {
            name: "报表".into(),
            sheets: Some(r#"[{"name":"销售","columns":["月","额"],"data":[[1,2]]},{"name":"成本","columns":["x"]}]"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    let tools: Vec<&str> = v.iter().map(|x| x.1.as_str()).collect();
    assert_eq!(
        tools,
        [
            "create_workspace_sheet",
            "get_all_sheets",
            "update_sheet",
            "table_put",
            "get_all_sheets",
            "get_range_as_csv",
            "get_range_as_csv"
        ]
    );
    assert_eq!(
        v[2].2,
        json!({ "nodeId": "N1", "sheetId": "s1", "title": "销售" })
    );
    assert_eq!(
        v[6].2,
        json!({ "nodeId": "N1", "sheetId": "s2", "range": "A1" })
    );

    let before = count(&c);
    for o in [
        SheetCreateWithDataOptions {
            name: "x".into(),
            ..Default::default()
        },
        SheetCreateWithDataOptions {
            name: "x".into(),
            values: Some("[[]]".into()),
            ..Default::default()
        },
        SheetCreateWithDataOptions {
            name: "x".into(),
            values: Some(r#"[[{"a":1}]]"#.into()),
            ..Default::default()
        },
        SheetCreateWithDataOptions {
            name: "x".into(),
            sheets: Some(r#"[{"name":"a","sheetId":"s"}]"#.into()),
            ..Default::default()
        },
        SheetCreateWithDataOptions {
            name: "x".into(),
            sheets: Some(r#"[{"name":"a","columns":["c"],"data":[[1,2]]}]"#.into()),
            ..Default::default()
        },
        SheetCreateWithDataOptions {
            name: "x".into(),
            values: Some(r#"[["a"]]"#.into()),
            styles: Some(r#"[{"row_sizes":[{"range":"1:2","type":"pixel"}]}]"#.into()),
            ..Default::default()
        },
    ] {
        assert!(!b.sheet().create_spreadsheet_with_data(o).await.ok);
    }
    assert_eq!(count(&c), before, "校验失败不发请求");

    // 写入后回读为空 → 失败，error_code 为 dws reason，data 带 details
    let (b, _) = bot(|tool, _| {
        Ok(match tool {
            "create_workspace_sheet" => json!({ "nodeId": "N1" }),
            "get_all_sheets" => json!({ "sheets": [{ "sheetId": "s1" }] }),
            "get_range_as_csv" => json!({ "csv": " , \n" }),
            _ => json!({ "success": true }),
        })
    });
    let r = b
        .sheet().create_spreadsheet_with_data(SheetCreateWithDataOptions {
            name: "x".into(),
            values: Some(r#"[["a"]]"#.into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("sheet_create_with_data_write_verification_failed")
    );
    assert_eq!(r.data.unwrap()["retryCreateSafe"], false);
}
