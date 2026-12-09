//! Runs the SingleStepTests spc700 suite (github.com/SingleStepTests/spc700) against our
//! sound CPU.
//!
//! There's one file per opcode (`00.json` ... `ff.json`), 1,000 tests each. A test gives
//! the registers and some memory before one instruction, and what they must be after. It
//! also lists every bus cycle the real chip does ("read", "write", or "wait" for a cycle
//! that doesn't touch memory), which we compare one by one.
//!
//! Download the suite first (about 100 MB, so it isn't in git):
//!     git clone --depth 1 https://github.com/SingleStepTests/spc700 tests/data/spc700
//! Then run:  cargo test --release --test spc700 -- --nocapture
//! Only some opcodes:  MODE7_SST=9e,df cargo test --release --test spc700 -- --nocapture

use mode7::spc700::{Bus, Spc700};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// ---------- a tiny JSON reader (just enough for these files) ----------

#[derive(Debug)]
enum Json {
    Null,
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap_or(&Json::Null),
            _ => &Json::Null,
        }
    }
    fn num(&self) -> Option<u32> {
        match self { Json::Num(n) => Some(*n as u32), _ => None }
    }
    fn arr(&self) -> &[Json] {
        match self { Json::Arr(v) => v, _ => &[] }
    }
    fn str(&self) -> &str {
        match self { Json::Str(s) => s, _ => "" }
    }
}

struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_space(&mut self) {
        while self.pos < self.text.len() && self.text[self.pos].is_ascii_whitespace() { self.pos += 1; }
    }
    fn value(&mut self) -> Json {
        self.skip_space();
        match self.text[self.pos] {
            b'{' => {
                self.pos += 1;
                let mut fields = Vec::new();
                loop {
                    self.skip_space();
                    if self.text[self.pos] == b'}' { self.pos += 1; break; }
                    let key = match self.value() { Json::Str(s) => s, other => panic!("bad key {other:?}") };
                    self.skip_space();
                    assert_eq!(self.text[self.pos], b':');
                    self.pos += 1;
                    let v = self.value();
                    fields.push((key, v));
                    self.skip_space();
                    if self.text[self.pos] == b',' { self.pos += 1; }
                }
                Json::Obj(fields)
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    if self.text[self.pos] == b']' { self.pos += 1; break; }
                    items.push(self.value());
                    self.skip_space();
                    if self.text[self.pos] == b',' { self.pos += 1; }
                }
                Json::Arr(items)
            }
            b'"' => {
                self.pos += 1;
                let start = self.pos;
                while self.text[self.pos] != b'"' { self.pos += 1; }
                let s = String::from_utf8_lossy(&self.text[start..self.pos]).into_owned();
                self.pos += 1;
                Json::Str(s)
            }
            b'n' => { self.pos += 4; Json::Null }
            b't' => { self.pos += 4; Json::Null }
            b'f' => { self.pos += 5; Json::Null }
            _ => {
                let start = self.pos;
                while self.pos < self.text.len() && matches!(self.text[self.pos], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.text[start..self.pos]).unwrap();
                Json::Num(s.parse().unwrap_or_else(|_| panic!("bad number {s:?}")))
            }
        }
    }
}

// ---------- a pretend sound computer: 64 KB of plain RAM that remembers every cycle ----------

/// One bus cycle. Reads remember the value too (None when the test doesn't say what
/// was there, because it's a throwaway read of memory the test didn't set up).
#[derive(Debug, PartialEq, Clone, Copy)]
enum Cycle {
    Read(u16, Option<u8>),
    Write(u16, u8),
    Wait,
}

struct TestBus {
    mem: HashMap<u16, u8>,
    log: Vec<Cycle>,
}

impl Bus for TestBus {
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.mem.get(&addr).copied();
        self.log.push(Cycle::Read(addr, v));
        v.unwrap_or(0)
    }
    fn write(&mut self, addr: u16, value: u8) {
        self.mem.insert(addr, value);
        self.log.push(Cycle::Write(addr, value));
    }
    fn idle(&mut self) {
        self.log.push(Cycle::Wait);
    }
}

fn same_cycle(got: Cycle, want: Cycle) -> bool {
    match (got, want) {
        // A read the test has no value for only needs the right address.
        (Cycle::Read(a, _), Cycle::Read(b, None)) => a == b,
        _ => got == want,
    }
}

/// Run one test. Returns (registers+memory+cycle count all right, every bus cycle right, what went wrong).
fn run_test(test: &Json) -> (bool, bool, String) {
    let initial = test.get("initial");
    let fin = test.get("final");
    let mut cpu = Spc700::new();
    cpu.a = initial.get("a").num().unwrap() as u8;
    cpu.x = initial.get("x").num().unwrap() as u8;
    cpu.y = initial.get("y").num().unwrap() as u8;
    cpu.sp = initial.get("sp").num().unwrap() as u8;
    cpu.pc = initial.get("pc").num().unwrap() as u16;
    cpu.psw = initial.get("psw").num().unwrap() as u8;
    let mut bus = TestBus { mem: HashMap::new(), log: Vec::new() };
    for pair in initial.get("ram").arr() {
        let p = pair.arr();
        bus.mem.insert(p[0].num().unwrap() as u16, p[1].num().unwrap() as u8);
    }

    let expected: Vec<Cycle> = test.get("cycles").arr().iter().map(|c| {
        let c = c.arr();
        match c[2].str() {
            "read" => Cycle::Read(c[0].num().unwrap() as u16, c[1].num().map(|v| v as u8)),
            "write" => Cycle::Write(c[0].num().unwrap() as u16, c[1].num().unwrap() as u8),
            _ => Cycle::Wait,
        }
    }).collect();

    // One instruction. SLEEP and STOP never end, so for those the test just shows the
    // first few cycles of sleeping; keep the halted chip going until we have as many.
    cpu.step(&mut bus);
    while cpu.halted && bus.log.len() < expected.len() { cpu.step(&mut bus); }

    let mut problems = Vec::new();
    let checks: [(&str, u32, u32); 6] = [
        ("pc", cpu.pc as u32, fin.get("pc").num().unwrap()),
        ("sp", cpu.sp as u32, fin.get("sp").num().unwrap()),
        ("psw", cpu.psw as u32, fin.get("psw").num().unwrap()),
        ("a", cpu.a as u32, fin.get("a").num().unwrap()),
        ("x", cpu.x as u32, fin.get("x").num().unwrap()),
        ("y", cpu.y as u32, fin.get("y").num().unwrap()),
    ];
    for (name, got, want) in checks {
        if got != want { problems.push(format!("{name}: got {got:02x} want {want:02x}")); }
    }
    for pair in fin.get("ram").arr() {
        let p = pair.arr();
        let addr = p[0].num().unwrap() as u16;
        let want = p[1].num().unwrap() as u8;
        let got = bus.mem.get(&addr).copied().unwrap_or(0);
        if got != want { problems.push(format!("ram[{addr:04x}]: got {got:02x} want {want:02x}")); }
    }
    if bus.log.len() != expected.len() {
        problems.push(format!("cycles: got {} want {}", bus.log.len(), expected.len()));
    }
    let state_ok = problems.is_empty();

    let mut bus_ok = state_ok;
    if state_ok {
        if let Some(i) = (0..expected.len()).find(|&i| !same_cycle(bus.log[i], expected[i])) {
            bus_ok = false;
            problems.push(format!("cycle {i}: got {:?} want {:?}", bus.log[i], expected[i]));
        }
    }
    if !bus_ok {
        problems.insert(0, format!("{}:", test.get("name").str()));
    }
    (state_ok, bus_ok, problems.join(" "))
}

#[derive(Default, Clone)]
struct FileResult {
    total: usize,
    state_pass: usize,
    bus_pass: usize,
    first_failure: String,
}

fn run_file(path: &Path) -> FileResult {
    let text = std::fs::read(path).unwrap();
    let tests = Parser { text: &text, pos: 0 }.value();
    let mut r = FileResult::default();
    for test in tests.arr() {
        let (state_ok, bus_ok, why) = run_test(test);
        r.total += 1;
        r.state_pass += state_ok as usize;
        r.bus_pass += bus_ok as usize;
        if !bus_ok && r.first_failure.is_empty() { r.first_failure = why; }
    }
    r
}

#[test]
fn singlestep_spc700() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/spc700/v1");
    if !dir.exists() {
        eprintln!("SingleStepTests spc700 not found at {} - skipping. See the top of tests/spc700.rs.", dir.display());
        return;
    }
    let only: Option<Vec<u8>> = std::env::var("MODE7_SST").ok().map(|s| {
        s.split(',').map(|h| u8::from_str_radix(h.trim(), 16).expect("MODE7_SST takes hex opcodes")).collect()
    });
    let jobs: Vec<(u8, PathBuf)> = (0..=255u8)
        .filter(|op| only.as_ref().is_none_or(|list| list.contains(op)))
        .map(|op| (op, dir.join(format!("{op:02x}.json"))))
        .filter(|(_, path)| path.exists())
        .collect();

    // Run the files on all CPU cores at once.
    let results: Mutex<HashMap<u8, FileResult>> = Mutex::new(HashMap::new());
    let next = Mutex::new(0usize);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let i = { let mut n = next.lock().unwrap(); let i = *n; *n += 1; i };
                let Some((op, path)) = jobs.get(i) else { break };
                let r = run_file(path);
                results.lock().unwrap().insert(*op, r);
            });
        }
    });
    let results = results.into_inner().unwrap();

    // Report: 16 opcodes per line, "op:bus-pass", then the totals.
    let (mut total, mut state_pass, mut bus_pass) = (0, 0, 0);
    let mut failures = Vec::new();
    let mut line = String::new();
    for op in 0..=255u8 {
        let Some(r) = results.get(&op) else { continue };
        total += r.total;
        state_pass += r.state_pass;
        bus_pass += r.bus_pass;
        if r.bus_pass != r.total { failures.push(format!("{op:02x}: {}/{} {}", r.bus_pass, r.total, r.first_failure)); }
        line += &format!("{op:02x}:{:>4} ", r.bus_pass);
        if op % 16 == 15 { println!("{line}"); line.clear(); }
    }
    if !line.is_empty() { println!("{line}"); }
    println!("\nALL: {state_pass}/{total} right registers+memory+cycle count, {bus_pass}/{total} right on every bus cycle");
    for f in failures.iter().take(60) { println!("FAIL {f}"); }
    assert!(failures.is_empty(), "{} opcode files have failures", failures.len());
}
