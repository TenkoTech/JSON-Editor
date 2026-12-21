//! Bounded presentation controls shared by independent format providers.
use crate::{json, Value};
use std::cmp::Ordering;

pub fn event_key(event: &Value) -> (&str, &str) {
    (event["type"].as_str().unwrap_or_default(), event["action"].as_str().unwrap_or_default())
}

pub fn clipped(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) { end -= 1; }
    &text[..end]
}

pub fn option(value: &str, label: &str) -> Value {
    json!({"value":value,"label":clipped(label, 256)})
}

pub struct Ui {
    pub path: String,
    pub revision: u32,
    nodes: Vec<Value>,
}

impl Ui {
    pub(crate) fn new(path: &str, revision: u32, embedded: bool) -> Self {
        let mut ui = Self { path: path.to_owned(), revision, nodes: Vec::new() };
        ui.nodes.push(json!({"id":"root","parent":null,"kind":"column","props":{"gap":"small"}}));
        if !embedded && !path.is_empty() {
            ui.push("filename", "root", "text", json!({"text":path,"variant":"strong","lines":1}));
        }
        ui.row("toolbar");
        if !embedded { ui.button("toolbar", "browse", "Browse", false); }
        if !path.is_empty() { ui.button("toolbar", "reload", "Reload", false); }
        ui
    }

    pub fn push(&mut self, id: &str, parent: &str, kind: &str, props: Value) {
        self.nodes.push(json!({"id":id, "parent":parent, "kind":kind, "props":props}));
    }

    pub fn row(&mut self, id: &str) {
        self.push(id, "root", "row", json!({"align":"center","wrap":true}));
    }

    pub fn caption(&mut self, id: &str, text: impl AsRef<str>) {
        self.push(id, "root", "text", json!({"text":text.as_ref(),"variant":"caption"}));
    }

    pub fn button(&mut self, parent: &str, action: &str, label: &str, disabled: bool) {
        self.push(action, parent, "button", json!({"action":action, "label":label, "disabled":disabled, "size":"compact"}));
    }

    pub fn check(&mut self, parent: &str, action: &str, label: &str, checked: bool) {
        self.push(action, parent, "checkbox", json!({"action":action,"label":label,"checked":checked}));
    }

    pub fn choices(&mut self, parent: &str, action: &str, label: &str, value: &str, options: Vec<Value>) {
        // Public widget v4 reserves size for segmented controls. A select
        // keeps the host's field height, including long heading lists.
        self.push(action, parent, "dropdown", json!({
            "action":action,"label":label,"value":value,"options":options
        }));
    }

    pub fn search(&mut self, parent: &str, action: &str, label: &str, query: &str) {
        self.push(action, parent, "search", json!({
            "action":action,"label":label,"placeholder":label,"labelHidden":true,"value":query
        }));
    }

    pub(crate) fn finish(self) -> Value { json!({"version":4,"nodes":self.nodes}) }
}

// A source page reserves room for 80 line numbers, even with a single
// extremely long line. File offsets always point to whole UTF-8 characters.
const PAGE_BYTES: usize = 48 * 1024;
const PAGE_LINES: usize = 80;
const HIT_LIMIT: usize = 10_000;

struct Page { start: usize, line: usize }

#[derive(Default)]
pub struct Source {
    text: String,
    pages: Vec<Page>,
    pub lines: usize,
    page: usize,
    numbers: bool,
    line_input: String,
    focus: Option<(usize, usize)>,
    query: String,
    match_case: bool,
    hits: Vec<usize>,
    hit: usize,
}

impl Source {
    pub fn text(&self) -> &str { &self.text }

    pub fn load(&mut self, text: String) {
        self.text = text;
        self.focus = None;
        self.pages.clear();
        self.lines = self.text.lines().count();
        let (mut start, mut line) = (0, 1);
        while start < self.text.len() {
            self.pages.push(Page { start, line });
            let mut end = start + clipped(&self.text[start..], PAGE_BYTES).len();
            if self.text.as_bytes().get(end) == Some(&b'\n') && self.text.as_bytes()[end-1] == b'\r' { end -= 1; }
            let mut consumed = 0;
            for (index, byte) in self.text.as_bytes()[start..end].iter().enumerate() {
                if *byte == b'\n' {
                    consumed += 1;
                    if consumed == PAGE_LINES { end = start + index + 1; break; }
                }
            }
            start = end;
            line += consumed;
        }
        self.page = self.page.min(self.pages.len().saturating_sub(1));
        self.find(false);
    }

    pub fn show_end(&mut self) {
        self.focus = None;
        self.page = self.pages.len().saturating_sub(1);
    }

    pub fn show_line(&mut self, line: usize) {
        let line = line.clamp(1, self.lines.max(1));
        let offset = if line == 1 { 0 } else {
            self.text.match_indices('\n').nth(line - 2).map_or(0, |(i, _)| i + 1)
        };
        self.focus = Some((line, offset));
        self.go_to(offset);
    }

    fn go_to(&mut self, offset: usize) {
        self.page = self.pages.partition_point(|p| p.start <= offset).saturating_sub(1);
    }

    fn find(&mut self, reset: bool) {
        self.hits.clear();
        if self.query.is_empty() { return; }
        // ASCII folding preserves byte offsets even in mixed-script files.
        let folded;
        let (text, query) = if self.match_case {
            (self.text.as_str(), self.query.as_str())
        } else {
            folded = (self.text.to_ascii_lowercase(), self.query.to_ascii_lowercase());
            (folded.0.as_str(), folded.1.as_str())
        };
        self.hits.extend(text.match_indices(query).take(HIT_LIMIT + 1).map(|(offset,_)| offset));
        self.hit = if reset { 0 } else { self.hit.min(self.hits.len().min(HIT_LIMIT).saturating_sub(1)) };
        if let Some(&offset) = self.hits.get(self.hit) { self.go_to(offset); }
    }

    pub fn event(&mut self, event: &Value) -> bool {
        let last = self.hits.len().min(HIT_LIMIT).saturating_sub(1);
        if matches!(event_key(event),
            ("input","find") | ("change","case") |
            ("activate","previous" | "next" | "first" | "last" | "hit-prev" | "hit-next"))
        {
            self.focus = None;
        }
        match event_key(event) {
            ("input", "find") => {
                self.query = clipped(event["value"].as_str().unwrap_or_default(), 1024).to_owned();
                self.find(true);
            }
            ("change", "case") => {
                self.match_case = event["value"] == true;
                self.find(true);
            }
            ("activate", direction @ ("hit-prev" | "hit-next")) if !self.hits.is_empty() => {
                self.hit = match direction {
                    "hit-prev" if self.hit == 0 => last,
                    "hit-prev" => self.hit - 1,
                    _ => (self.hit + 1) % (last + 1),
                };
                self.go_to(self.hits[self.hit]);
            }
            ("activate", "previous") => self.page = self.page.saturating_sub(1),
            ("activate", "next") if self.page + 1 < self.pages.len() => self.page += 1,
            ("activate", "first") => self.page = 0,
            ("activate", "last") => self.page = self.pages.len().saturating_sub(1),
            ("change", "numbers") => self.numbers = event["value"] == true,
            ("input", "line") => self.line_input = clipped(event["value"].as_str().unwrap_or_default(), 10).to_owned(),
            ("activate", "go") => {
                let Ok(line) = self.line_input.parse::<usize>() else { return false };
                self.show_line(line);
                self.line_input = line.clamp(1, self.lines.max(1)).to_string();
            }
            _ => return false,
        }
        true
    }

    pub fn draw(&self, ui: &mut Ui) {
        let Some(page) = self.pages.get(self.page) else {
            ui.caption("empty", "This file is empty.");
            return;
        };
        ui.row("search");
        ui.search("search", "find", "Find text", &self.query);
        ui.check("search", "case", "Match case", self.match_case);
        if !self.query.is_empty() {
            ui.button("search", "hit-prev", "Previous match", self.hits.is_empty());
            ui.button("search", "hit-next", "Next match", self.hits.is_empty());
            if let Some(&offset) = self.hits.get(self.hit) {
                let line = 1 + self.text.as_bytes()[..offset].iter().filter(|b| **b == b'\n').count();
                let stop = offset + self.query.len();
                let mut begin = offset.saturating_sub(55);
                while !self.text.is_char_boundary(begin) { begin += 1; }
                let prefix = self.text[begin..offset].rsplit('\n').next().unwrap_or_default();
                let suffix = clipped(&self.text[stop..], 72).split('\n').next().unwrap_or_default();
                let more = if self.hits.len() > HIT_LIMIT { "+" } else { "" };
                ui.caption("match", format!("{} of {}{more} · Line {line} · {prefix}⟦{}⟧{suffix}",
                    self.hit + 1, self.hits.len().min(HIT_LIMIT), &self.text[offset..stop]));
            } else { ui.caption("match", "No matches."); }
        }
        ui.row("pages");
        if self.pages.len() > 1 {
            let end = self.page + 1 == self.pages.len();
            ui.button("pages", "first", "First", self.page == 0);
            ui.button("pages", "previous", "Previous", self.page == 0);
            ui.push("page", "pages", "text", json!({"variant":"caption","text":format!("{} / {}", self.page+1,self.pages.len())}));
            ui.button("pages", "next", "Next", end);
            ui.button("pages", "last", "Last", end);
        }
        ui.check("pages", "numbers", "Line numbers", self.numbers);
        if self.lines > 1 {
            ui.push("line", "pages", "input", json!({"label":"Line", "action":"line", "inputType":"text",
                "value":self.line_input, "maxBytes":10, "placeholder":format!("1–{}",self.lines)}));
            ui.button("pages", "go", "Go", self.line_input.parse::<usize>().is_err());
        }
        if let Some((line, offset)) = self.focus {
            let target = self.text[offset..].lines().next().unwrap_or_default();
            let excerpt = clipped(target, 240);
            let more = if excerpt.len() < target.len() { "…" } else { "" };
            ui.caption("target", format!("Line {line} · {excerpt}{more}"));
        }
        let end = self.pages.get(self.page+1).map_or(self.text.len(), |p| p.start);
        let slice = &self.text[page.start..end];
        let content = if self.numbers {
            slice.split_inclusive('\n').enumerate().map(|(index,line)| format!("{:>5}  {line}",page.line + index)).collect::<String>()
        } else { slice.to_owned() };
        ui.push("content", "root", "text", json!({"text":content,"variant":"mono"}));
    }

    pub fn save(&self) -> Value { json!({"page":self.page,"numbers":self.numbers,"case":self.match_case}) }
    pub fn restore(&mut self, state: &Value) {
        self.page = state["page"].as_u64().unwrap_or_default().min(20_000) as usize;
        self.numbers = state["numbers"] == true;
        self.match_case = state["case"] == true;
    }
}

/// Format decoders bound the table to 10,000 rows, 64 columns, 50,000
/// cells and 2 KiB per value. Rendering only the visible slice leaves room
/// for controls and the selected record even with maximum JSON escaping.
const ROWS: usize = 14;
const COLUMNS: usize = 4;

// Integer IDs often exceed the precision of a floating-point value. Sort
// the normalized digits as signed integers without narrowing or allocating.
fn integer(value: &str) -> Option<(bool, &str)> {
    let value = value.trim();
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let digits = digits.trim_start_matches('0');
    Some((value.starts_with('-') && !digits.is_empty(), digits))
}

fn compare_integer((a_neg, a): (bool, &str), (b_neg, b): (bool, &str)) -> Ordering {
    let magnitude = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
    b_neg.cmp(&a_neg).then(if a_neg { magnitude.reverse() } else { magnitude })
}

#[derive(Default)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Default)]
pub struct Grid {
    table: Table,
    order: Vec<usize>,
    query: String,
    sort: usize,
    descending: Option<bool>,
    page: usize,
    column: usize,
    selected: Option<usize>,
}

impl Grid {
    pub fn load(&mut self, table: Table) {
        self.table = table;
        self.selected = None;
        if self.sort >= self.table.columns.len() { self.sort = 0; self.descending = None; }
        self.filter();
    }

    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let rows = &self.table.rows;
        self.order = rows.iter().enumerate().filter(|(_, row)| {
            query.is_empty() || row.iter().any(|value| value.to_lowercase().contains(&query))
        }).map(|(index,_)| index).collect();
        if let Some(reverse) = self.descending {
            let column = self.sort;
            let field = |index: usize| rows[index].get(column).map_or("", |v| v.as_str());
            // Choose a single comparison for the whole column. Mixing
            // numeric and lexical pairs would violate transitivity.
            let number = |v: &str| v.trim().parse::<f64>().ok().filter(|n| n.is_finite());
            let integers = self.order.iter().all(|&i| field(i).is_empty() || integer(field(i)).is_some());
            let numeric = !integers && self.order.iter().all(|&i| field(i).is_empty() || number(field(i)).is_some());
            self.order.sort_by(|&a, &b| {
                let (left, right) = (field(a), field(b));
                if left.is_empty() || right.is_empty() { return left.is_empty().cmp(&right.is_empty()); }
                let order = if integers {
                    compare_integer(integer(left).unwrap(), integer(right).unwrap())
                } else if numeric {
                    number(left).partial_cmp(&number(right)).unwrap_or(Ordering::Equal)
                } else { left.cmp(right) };
                if reverse { order.reverse() } else { order }
            });
        }
        self.page = self.page.min(self.order.len().saturating_sub(1) / ROWS);
        self.column = self.column.min(self.table.columns.len().saturating_sub(1) / COLUMNS);
    }

    pub fn event(&mut self, event: &Value) -> bool {
        match event_key(event) {
            ("input", "filter") => {
                self.query = clipped(event["value"].as_str().unwrap_or_default(), 1024).to_owned();
                self.page = 0;
                self.filter();
            }
            ("change", "sort") => {
                let Some(column) = event["value"].as_str().and_then(|s| s.parse::<usize>().ok())
                    .filter(|&column| column < self.table.columns.len()) else { return false };
                self.sort = column;
                self.column = column / COLUMNS;
                self.page = 0;
                self.descending = Some(false);
                self.filter();
            }
            ("activate", action @ ("ascending" | "descending" | "original")) => {
                self.descending = (action != "original").then_some(action == "descending");
                self.page = 0;
                self.filter();
            }
            ("activate", "previous") => self.page = self.page.saturating_sub(1),
            ("activate", "next") if (self.page + 1) * ROWS < self.order.len() => self.page += 1,
            ("activate", "left") => { self.column = self.column.saturating_sub(1); return true; }
            ("activate", "right") if (self.column + 1) * COLUMNS < self.table.columns.len() => {
                self.column += 1;
                return true;
            }
            (kind @ ("select" | "open"), "grid") => {
                let id = if kind == "select" { &event["rowIds"][0] } else { &event["rowId"] };
                self.selected = id.as_str().and_then(|s| s.strip_prefix('r')?.parse::<usize>().ok())
                    .filter(|i| self.order.iter().skip(self.page * ROWS).take(ROWS).any(|row| row == i));
                return true;
            }
            ("activate", "close-detail") => {}
            _ => return false,
        }
        self.selected = None;
        true
    }

    pub fn draw(&self, ui: &mut Ui) {
        let count = self.order.len();
        let width = self.table.columns.len();
        if width == 0 { ui.caption("empty", "This document has no fields."); return; }
        ui.row("tools");
        ui.search("tools", "filter", "Filter all fields", &self.query);
        let options = self.table.columns.iter().enumerate().map(|(i, label)|
            option(&i.to_string(), &format!("{} · {label}", i+1))).collect();
        ui.choices("tools", "sort", "Sort by", &self.sort.to_string(), options);
        ui.button("tools", "ascending", "Ascending", self.descending == Some(false));
        ui.button("tools", "descending", "Descending", self.descending == Some(true));
        ui.button("tools", "original", "File order", self.descending.is_none());
        let first = self.page * ROWS;
        let last = (first + ROWS).min(count);
        let start = self.column * COLUMNS;
        let end = (start + COLUMNS).min(width);
        ui.row("pages");
        if count > ROWS {
            ui.button("pages", "previous", "Previous", first == 0);
            ui.button("pages", "next", "Next", last == count);
        }
        let range = if count == 0 { "0".into() } else { format!("{}–{last}",first+1) };
        let filtered = if self.query.is_empty() { String::new() } else { format!(" matches · {} total",self.table.rows.len()) };
        ui.push("range","pages","text",json!({"variant":"caption","text":format!(
            "Rows {range} of {count}{filtered} · Columns {}–{end} of {width}",start+1)}));
        if width > COLUMNS {
            ui.button("pages", "left", "Left", start == 0);
            ui.button("pages", "right", "Right", end == width);
        }
        let mut columns = Vec::new();
        for i in start..end {
            let label = &self.table.columns[i];
            let header = if label.is_empty() || label.len() > 256 {
                let name = format!("Column {}",i+1);
                if !label.is_empty() {
                    ui.push(&format!("header{i}"),"root","text",json!({"variant":"caption","text":format!("{name} · {label}"),"lines":1,"expandable":true}));
                }
                name
            } else { label.clone() };
            columns.push(json!({"id":format!("c{i}"),"header":header}));
        }
        let rows: Vec<Value> = self.order[first..last].iter().map(|&index| {
            let mut cells = json!({});
            for i in start..end {
                if let Some(value) = self.table.rows[index].get(i) { cells[format!("c{i}")] = json!(value); }
            }
            json!({"id":format!("r{index}"),"label":(index+1).to_string(),"cells":cells})
        }).collect();
        let selected: Vec<String> = self.selected.iter().map(|i| format!("r{i}")).collect();
        ui.push("grid","root","table",json!({
            "action":"grid","label":"#","columns":columns,"total":rows.len(),"rows":rows,"pageSize":ROWS,
            "multiSelect":false,"selected":selected,"emptyText":if self.query.is_empty() {"No data rows in this file."} else {"No matching rows."}
        }));
        if let Some(index) = self.selected {
            ui.row("record");
            ui.push("row-number", "record", "text", json!({"text":format!("Source row {}",index+1),"variant":"strong"}));
            ui.button("record", "close-detail", "Close details", false);
            for i in start..end {
                let value = self.table.rows[index].get(i).map_or("",String::as_str);
                ui.push(&format!("field{i}"),"root","property",json!({"layout":"stacked","mono":true,
                    "label":clipped(&self.table.columns[i],256),"value":value}));
            }
        }
    }

    pub fn save(&self) -> Value {
        json!({"page":self.page, "column":self.column, "sort":self.sort, "descending":self.descending})
    }

    pub fn restore(&mut self, state: &Value) {
        self.page = state["page"].as_u64().unwrap_or_default().min(10_000) as usize;
        self.column = state["column"].as_u64().unwrap_or_default().min(64) as usize;
        self.sort = state["sort"].as_u64().unwrap_or_default().min(64) as usize;
        self.descending = state["descending"].as_bool();
    }
}
