//! Tables and a path explorer over the original tokens. No JSON number
//! crosses the widget boundary as an imprecise JavaScript number.
use serde::de::{Error, MapAccess, SeqAccess, Visitor};
use serde::Deserializer;
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use tenko_data_viewer::{clipped, event_key, json, Grid, Source, Table, Ui, Value, Viewer};

tenko_data_viewer::export_viewer!(Json);

const MAX_ROWS: usize = 10_000;
const MAX_CELL_BYTES: usize = 2048;
const TOO_MANY_ROWS: &str = "Split this JSON into files with at most 10,000 rows each.";
const TOO_WIDE: &str = "Choose records with at most 64 columns and 50,000 total cells.";

// Do not let a very wide object allocate a map for every key before checking
// its size. Reject duplicate fields instead of silently replacing a value.
struct Fields(usize);

impl<'a> Visitor<'a> for Fields {
    type Value = BTreeMap<String, &'a RawValue>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<M: MapAccess<'a>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut fields = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.len() == self.0 {
                return Err(M::Error::custom(format!("An object exceeds {} fields.", self.0)));
            }
            if key.len() > MAX_CELL_BYTES {
                return Err(M::Error::custom("A field name exceeds 2 KiB."));
            }
            if fields.insert(key, map.next_value()?).is_some() {
                return Err(M::Error::custom("Remove duplicate JSON field names."));
            }
        }
        Ok(fields)
    }
}

fn fields(value: &RawValue, limit: usize) -> Result<BTreeMap<String, &RawValue>, String> {
    serde_json::Deserializer::from_str(value.get())
        .deserialize_map(Fields(limit))
        .map_err(|e| e.to_string())
}

fn cell(value: &RawValue) -> Result<String, String> {
    if value.get().len() > MAX_CELL_BYTES {
        return Err("A JSON cell exceeds 2 KiB. Open a smaller record.".into());
    }
    Ok(value.get().to_owned())
}

// Record arrays and NDJSON share a schema formed from all their keys. Keep
// missing fields blank, even when a later record introduces a new column.
fn records(values: &[&RawValue]) -> Result<Table, String> {
    let mut columns = Vec::new();
    let mut positions = BTreeMap::new();
    let mut rows = Vec::with_capacity(values.len());
    for (index, value) in values.iter().enumerate() {
        let mut row = vec![String::new(); columns.len()];
        for (key, raw) in fields(value, 64)? {
            let label = if key.trim().is_empty() { format!("{key:?}") } else { key.clone() };
            if label.len() > MAX_CELL_BYTES {
                return Err("A JSON column title exceeds 2 KiB.".into());
            }
            let column = *positions.entry(key).or_insert_with(|| {
                columns.push(label);
                row.push(String::new());
                columns.len() - 1
            });
            if columns.len() > 64 || columns.len() * values.len() > 50_000 {
                return Err(TOO_WIDE.into());
            }
            row[column] = cell(raw).map_err(|e| format!("Record {}. {e}", index + 1))?;
        }
        rows.push(row);
    }
    if columns.is_empty() {
        columns.push("Value".into());
        for row in &mut rows {
            row.push("{}".into());
        }
    }
    for row in &mut rows {
        row.resize_with(columns.len(), String::new);
    }
    Ok(Table { columns, rows })
}

fn decode(path: &str, text: &str) -> Result<Table, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut values: Vec<&RawValue> = Vec::new();
    if path.to_ascii_lowercase().ends_with(".ndjson") {
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            if values.len() == MAX_ROWS {
                return Err(TOO_MANY_ROWS.into());
            }
            values.push(serde_json::from_str(line.trim())
                .map_err(|e| format!("Check NDJSON line {}. {e}", index + 1))?);
        }
    } else if text.trim_start().starts_with('[') {
        values = array(text)?;
    } else {
        let value: &RawValue = serde_json::from_str(text).map_err(|e| format!("Check the JSON. {e}"))?;
        if value.get().starts_with('{') {
            let mut rows = Vec::new();
            for (key, raw) in fields(value, MAX_ROWS)? {
                let pointer = format!("/{}", key.replace('~', "~0").replace('/', "~1"));
                if pointer.len() > MAX_CELL_BYTES {
                    return Err("A JSON pointer exceeds 2 KiB.".into());
                }
                rows.push(vec![pointer, cell(raw)?]);
            }
            return Ok(Table {
                columns: vec!["JSON pointer".into(), "Value".into()],
                rows,
            });
        }
        values.push(value);
    }
    if values.len() > MAX_ROWS {
        return Err(TOO_MANY_ROWS.into());
    }
    if !values.is_empty() && values.iter().all(|v| v.get().starts_with('{')) {
        return records(&values);
    }
    let mut rows = Vec::with_capacity(values.len());
    for value in values {
        rows.push(vec![cell(value)?]);
    }
    Ok(Table { columns: vec!["Value".into()], rows })
}

// Bound allocation before accepting a wide array. The raw tokens stay
// borrowed from the original until the visible projection has been made.
struct Array;
impl<'a> Visitor<'a> for Array {
    type Value = Vec<&'a RawValue>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a JSON array") }
    fn visit_seq<S: SeqAccess<'a>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element::<&'a RawValue>()? {
            if values.len() >= MAX_ROWS { return Err(S::Error::custom(TOO_MANY_ROWS)); }
            values.push(value);
        }
        Ok(values)
    }
}

fn array(text: &str) -> Result<Vec<&RawValue>, String> {
    let mut input = serde_json::Deserializer::from_str(text);
    let values = input.deserialize_seq(Array).map_err(|e| format!("Check the JSON array. {e}"))?;
    input.end().map_err(|e| format!("Check the JSON array. {e}"))?;
    Ok(values)
}

#[derive(Clone)]
struct Field {
    key: String,
    span: Range<usize>,
}

const PAGE: usize = 12;
const MAX_DEPTH: usize = 64;

#[derive(Default)]
struct Json {
    source: Source,
    grid: Grid,
    table_error: Option<String>,
    ndjson: bool,
    mode: usize,
    stack: Vec<(Field, usize)>,
    children: Vec<Field>,
    page: usize,
    query: String,
    error: Option<String>,
}

impl Json {
    fn current(&self) -> &str {
        let text = self.source.text();
        if let Some((field,_)) = self.stack.last() { &text[field.span.clone()] }
        else { text.trim_start_matches('\u{feff}').trim() }
    }

    fn children(&self) -> Result<Vec<Field>, String> {
        let text = self.current();
        // All RawValues are borrowed from self.source. Keep offsets instead
        // of cloning a large subtree for every level the reader opens.
        let field = |key: String, raw: &RawValue| {
            let start = raw.get().as_ptr() as usize - self.source.text().as_ptr() as usize;
            Field { key, span:start..start+raw.get().len() }
        };
        if self.ndjson && self.stack.is_empty() {
            let mut result = Vec::new();
            for (i,line) in text.lines().enumerate() {
                if line.trim().is_empty() { continue; }
                if result.len() == MAX_ROWS { return Err(TOO_MANY_ROWS.into()); }
                let raw = serde_json::from_str(line.trim()).map_err(|e| format!("Check NDJSON line {}. {e}",i+1))?;
                result.push(field(result.len().to_string(),raw));
            }
            return Ok(result);
        }
        let raw: &RawValue = serde_json::from_str(text).map_err(|e| format!("Check the JSON. {e}"))?;
        match raw.get().as_bytes()[0] {
            b'{' => Ok(fields(raw, MAX_ROWS)?.into_iter().map(|(key,value)| field(key,value)).collect()),
            b'[' => Ok(array(text)?.into_iter().enumerate().map(|(i,v)| field(i.to_string(),v)).collect()),
            _ => Ok(Vec::new()),
        }
    }

    fn refresh(&mut self) {
        self.query.clear();
        self.error = match self.children() {
            Ok(children) => { self.children = children; None }
            Err(error) => { self.children.clear(); Some(error) }
        };
        self.page = self.page.min(self.children.len().saturating_sub(1)/PAGE);
    }

    fn visible(&self) -> Vec<usize> {
        let query = self.query.to_lowercase();
        self.children.iter().enumerate().filter(|(_, c)| query.is_empty()
            || c.key.to_lowercase().contains(&query)
            || self.source.text()[c.span.clone()].to_lowercase().contains(&query))
            .map(|(i,_)| i).collect()
    }

    fn explore(&self, ui: &mut Ui) {
        ui.row("parent");
        ui.button("parent","root-field","Root",self.stack.is_empty());
        ui.button("parent","up","Up",self.stack.is_empty());
        let path = self.stack.iter().map(|(f,_)| format!("/{}",f.key.replace('~',"~0").replace('/',"~1"))).collect::<String>();
        let location = if path.is_empty() { "Root" } else { clipped(&path, 4096) };
        ui.push("pointer","root","text",json!({"text":location,"variant":"mono","lines":1,"expandable":true}));
        if let Some(error) = &self.error {
            ui.caption("error", error);
        } else if self.children.is_empty() {
            let raw = self.current();
            let snippet = clipped(raw, 60 * 1024);
            ui.push("literal","root","text",json!({"text":snippet,"variant":"mono"}));
            if raw.len() > snippet.len() { ui.caption("more","Open Source to read the complete value."); }
        } else {
            let items = self.visible();
            let start = self.page * PAGE;
            let end = (start+PAGE).min(items.len());
            ui.search("parent","find-field","Filter keys and values",&self.query);
            ui.button("parent","prev-field","Previous",self.page == 0);
            ui.button("parent","next-field","Next",end == items.len());
            let count = if items.is_empty() { "No matching fields.".into() }
                else { format!("{}–{end} of {} · Choose a key to inspect its value",start+1,items.len()) };
            ui.caption("count",count);
            for &index in &items[start..end] {
                let child = &self.children[index];
                let raw = &self.source.text()[child.span.clone()];
                let key = if child.key.trim().is_empty() { format!("{:?}",child.key) } else { child.key.clone() };
                let id = format!("entry{index}");
                ui.row(&id);
                ui.button(&id,&format!("enter{index}"),clipped(&key, 256),self.stack.len() == MAX_DEPTH);
                ui.push(&format!("value{index}"),&id,"text",json!({
                    "text":clipped(raw, 1024),"variant":"mono","lines":1,"expandable":true
                }));
            }
            if self.stack.len() == MAX_DEPTH { ui.caption("depth","Depth limit reached. Open Source for the remaining levels."); }
        }
    }
}

impl Viewer for Json {
    fn defaults(&mut self, settings: &Value) {
        self.mode = match settings["start-view"].as_str() {
            Some("source") => 2,
            Some("explore") => 1,
            _ if self.table_error.is_some() => 1,
            _ => 0,
        };
    }

    fn load(&mut self, path: &str, text: String) -> Result<(), String> {
        // Folder watches and the document sync binding can announce the
        // same save. A duplicate must not reset drill-down or filters.
        if !text.is_empty() && self.source.text() == text { return Ok(()); }
        self.ndjson = path.to_ascii_lowercase().ends_with(".ndjson");
        self.table_error = match decode(path,&text) {
            Ok(table) => { self.grid.load(table); None }
            Err(error) => { self.grid = Grid::default(); Some(error) }
        };
        self.source.load(text);
        // A document replacement invalidates every old byte offset.
        self.stack.clear();
        self.refresh();
        if self.mode == 0 && self.table_error.is_some() { self.mode = 1; }
        Ok(())
    }

    fn draw(&mut self, ui: &mut Ui) {
        ui.button("toolbar","table","Table",self.mode == 0);
        ui.button("toolbar","explore","Explore",self.mode == 1);
        ui.button("toolbar","source","Source",self.mode == 2);
        match self.mode {
            1 => self.explore(ui),
            2 => self.source.draw(ui),
            _ => if let Some(error) = &self.table_error {
                ui.caption("error",error);
                ui.caption("tip","Use Explore to inspect individual values or Source for the original document.");
            } else { self.grid.draw(ui); },
        }
    }

    fn event(&mut self, event: &Value) -> bool {
        match event_key(event) {
            ("activate","table") => self.mode = 0,
            ("activate","explore") => self.mode = 1,
            ("activate","source") => self.mode = 2,
            _ if self.mode == 0 => return self.table_error.is_none() && self.grid.event(event),
            _ if self.mode == 2 => return self.source.event(event),
            ("input","find-field") => {
                self.query = clipped(event["value"].as_str().unwrap_or_default(),1024).to_owned();
                self.page = 0;
            }
            ("activate","prev-field") => self.page = self.page.saturating_sub(1),
            ("activate","next-field") if (self.page+1)*PAGE < self.visible().len() => self.page += 1,
            ("activate","root-field") => { self.stack.clear(); self.page = 0; self.refresh(); }
            ("activate","up") => {
                let Some((_,previous_page)) = self.stack.pop() else { return false };
                self.page = previous_page;
                self.refresh();
            }
            ("activate",action) if self.stack.len() < MAX_DEPTH => {
                let Some(index) = action.strip_prefix("enter").and_then(|s| s.parse::<usize>().ok()) else { return false };
                if !self.visible().iter().skip(self.page*PAGE).take(PAGE).any(|&i| i == index) { return false; }
                self.stack.push((self.children[index].clone(),self.page));
                self.page = 0;
                self.refresh();
            }
            _ => return false,
        }
        true
    }

    fn save(&self) -> Value { json!({"mode":self.mode, "grid":self.grid.save(), "source":self.source.save()}) }
    fn restore(&mut self, state: &Value) {
        self.mode = state["mode"].as_u64().filter(|&v| v <= 2).unwrap_or_default() as usize;
        self.grid.restore(state.get("grid").unwrap_or(state));
        self.source.restore(&state["source"]);
    }
}
