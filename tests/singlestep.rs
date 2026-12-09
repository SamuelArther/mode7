//! Runs the SingleStepTests 65816 suite (github.com/SingleStepTests/65816) against our CPU.
//!
//! Each opcode has two files: `xx.e.json` (emulation mode) and `xx.n.json` (native mode),
//! with 10,000 tests each (MVN/MVP have fewer). A test gives the CPU registers and some
//! memory before one instruction, and what they must be after. It also lists every bus
//! cycle the real chip does, which we compare one by one.
//!
//! Download the suite first (it's about 2.6 GB, so it isn't in git):
//!     tests/data/65816/v1/00.e.json ... ff.n.json
//! Then run:  cargo test --release --test singlestep -- --nocapture
//! Only some opcodes:  MODE7_SST=a9,54 cargo test --release --test singlestep -- --nocapture

use mode7::cpu::{Bus, Cpu};
use mode7::disasm::MNEMONICS;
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
            b't' => { self.pos += 4; Json::Null } // true/false never matter here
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

fn parse_json(text: &[u8]) -> Json {
    Parser { text, pos: 0 }.value()
}

// ---------- a pretend computer: 16 MB of plain RAM that remembers every cycle ----------

#[derive(Debug, PartialEq, Clone, Copy)]
enum Cycle {
    Read(u32, u8),
    Write(u32, u8),
    Idle,
}

struct TestBus {
    mem: HashMap<u32, u8>,
    log: Vec<Cycle>,
}

impl Bus for TestBus {
    fn read(&mut self, addr: u32) -> u8 {
        let v = *self.mem.get(&addr).unwrap_or(&0);
        self.log.push(Cycle::Read(addr, v));
        v
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.mem.insert(addr, value);
        self.log.push(Cycle::Write(addr, value));
    }
    fn idle(&mut self) {
        self.log.push(Cycle::Idle);
    }
}

fn load_state(cpu: &mut Cpu, state: &Json) {
    cpu.e = state.get("e").num().unwrap() != 0;
    cpu.a = state.get("a").num().unwrap() as u16;
    cpu.x = state.get("x").num().unwrap() as u16;
    cpu.y = state.get("y").num().unwrap() as u16;
    cpu.s = state.get("s").num().unwrap() as u16;
    cpu.d = state.get("d").num().unwrap() as u16;
    cpu.pc = state.get("pc").num().unwrap() as u16;
    cpu.pbr = state.get("pbr").num().unwrap() as u8;
    cpu.dbr = state.get("dbr").num().unwrap() as u8;
    cpu.set_p(state.get("p").num().unwrap() as u8);
    // The test files don't bother keeping S in page 1 for emulation mode, but the real chip always does.
    if cpu.e { cpu.s = 0x0100 | (cpu.s & 0xff); }
    cpu.waiting = false;
    cpu.stopped = false;
    cpu.nmi_pending = false;
    cpu.irq_line = false;
}

/// The one place we trust a real SNES over these files: (dp,X) in emulation mode with the
/// low byte of D not zero, when the pointer's 2 bytes straddle a page. These files read the
/// high byte from the next page; gilyon's cputest, checked on real hardware, shows it wraps
/// back to the start of the same page (see `mode_dp_x_indirect` in src/cpu.rs). Our CPU does
/// what the hardware does, so these few tests are left out.
fn real_hardware_differs(cpu: &Cpu, bus: &TestBus) -> bool {
    let pc = (cpu.pbr as u32) << 16 | cpu.pc as u32;
    let opcode = *bus.mem.get(&pc).unwrap_or(&0);
    let dp_x_indirect = opcode & 0x1f == 0x01; // ORA/AND/EOR/ADC/STA/LDA/CMP/SBC (dp,X)
    if !(cpu.e && cpu.d & 0xff != 0 && dp_x_indirect) { return false; }
    let operand = *bus.mem.get(&((pc & 0xff0000) | (pc.wrapping_add(1) & 0xffff))).unwrap_or(&0) as u16;
    let at = cpu.d.wrapping_add(operand).wrapping_add(cpu.x & 0xff);
    at & 0xff == 0xff
}

/// Run one test. Returns (registers+memory+cycle count all right, every bus cycle right, what went wrong).
fn run_test(test: &Json) -> (bool, bool, String) {
    let initial = test.get("initial");
    let fin = test.get("final");
    let mut cpu = Cpu::new();
    load_state(&mut cpu, initial);
    let mut bus = TestBus { mem: HashMap::new(), log: Vec::new() };
    for pair in initial.get("ram").arr() {
        let p = pair.arr();
        bus.mem.insert(p[0].num().unwrap(), p[1].num().unwrap() as u8);
    }
    if real_hardware_differs(&cpu, &bus) { return (true, true, String::new()); }

    // The expected bus cycles. WAI and STP end with a marker "cycle" with no address
    // (meaning "the chip is now asleep"), which isn't a real cycle.
    let pc = (cpu.pbr as u32) << 16 | cpu.pc as u32;
    let wdm = bus.mem.get(&pc) == Some(&0x42);
    let expected: Vec<Cycle> = test.get("cycles").arr().iter().enumerate().filter_map(|(i, c)| {
        let c = c.arr();
        let addr = c[0].num()?;
        let flags = c[2].str().as_bytes();
        let write = flags[3] == b'w';
        let active = flags[0] == b'd' || flags[1] == b'p' || flags[2] == b'v';
        // The other place we trust a real SNES: WDM ($42). These files make its second
        // cycle an idle one; on a real SNES it reads the operand byte at PC+1. Proof:
        // byuu's test_hdmatiming (results recorded on a real SNES) puts 3 WDMs in front of
        // a run of NOPs on purpose, to move the CPU's cycles against HDMA ("CPU sync
        // cycle = 8"). An idle cycle is always 6 master clocks on the SNES, so 3 WDMs of
        // fetch + idle (8 + 6) would line up exactly like 3 NOPs and change nothing; its
        // test 2 only comes out right when WDM's second cycle is an 8-clock ROM read.
        // Everything else about these WDM tests (registers, memory, cycle count) is
        // still checked.
        if wdm && i == 1 { return Some(Cycle::Read(addr, *bus.mem.get(&addr).unwrap_or(&0))); }
        Some(if write {
            Cycle::Write(addr, c[1].num().unwrap_or(0) as u8)
        } else if active {
            Cycle::Read(addr, c[1].num().unwrap_or(0) as u8)
        } else {
            Cycle::Idle
        })
    }).collect();

    // Run the instruction. MVN/MVP keep repeating themselves until the whole block is
    // copied, and the test expects the whole copy.
    let start_pc = cpu.pc;
    loop {
        cpu.step(&mut bus);
        if cpu.pc != start_pc || bus.log.len() >= expected.len() || cpu.waiting || cpu.stopped { break; }
    }

    let mut problems = Vec::new();
    let checks: [(&str, u32, u32); 10] = [
        ("pc", cpu.pc as u32, fin.get("pc").num().unwrap()),
        ("s", cpu.s as u32, fin.get("s").num().unwrap()),
        ("p", cpu.p as u32, fin.get("p").num().unwrap()),
        ("a", cpu.a as u32, fin.get("a").num().unwrap()),
        ("x", cpu.x as u32, fin.get("x").num().unwrap()),
        ("y", cpu.y as u32, fin.get("y").num().unwrap()),
        ("dbr", cpu.dbr as u32, fin.get("dbr").num().unwrap()),
        ("d", cpu.d as u32, fin.get("d").num().unwrap()),
        ("pbr", cpu.pbr as u32, fin.get("pbr").num().unwrap()),
        ("e", cpu.e as u32, fin.get("e").num().unwrap()),
    ];
    for (name, got, want) in checks {
        if got != want { problems.push(format!("{name}: got {got:x} want {want:x}")); }
    }
    for pair in fin.get("ram").arr() {
        let p = pair.arr();
        let addr = p[0].num().unwrap();
        let want = p[1].num().unwrap() as u8;
        let got = *bus.mem.get(&addr).unwrap_or(&0);
        if got != want { problems.push(format!("ram[{addr:06x}]: got {got:02x} want {want:02x}")); }
    }
    if bus.log.len() != expected.len() {
        problems.push(format!("cycles: got {} want {}", bus.log.len(), expected.len()));
    }
    let state_ok = problems.is_empty();

    let mut bus_ok = state_ok;
    if state_ok {
        if let Some(i) = (0..expected.len()).find(|&i| bus.log[i] != expected[i]) {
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
    let tests = parse_json(&text);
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
fn singlestep_65816() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/65816/v1");
    if !dir.exists() {
        eprintln!("SingleStepTests not found at {} - skipping. See the top of tests/singlestep.rs.", dir.display());
        return;
    }
    let only: Option<Vec<u8>> = std::env::var("MODE7_SST").ok().map(|s| {
        s.split(',').map(|h| u8::from_str_radix(h.trim(), 16).expect("MODE7_SST takes hex opcodes")).collect()
    });

    // Every (opcode, mode) file we're going to run.
    let mut jobs = Vec::new();
    for op in 0..=255u8 {
        if let Some(list) = &only { if !list.contains(&op) { continue; } }
        for mode in ["e", "n"] {
            let path = dir.join(format!("{op:02x}.{mode}.json"));
            if path.exists() { jobs.push((op, mode, path)); }
        }
    }

    // Run the files on all CPU cores at once.
    let results: Mutex<HashMap<(u8, &str), FileResult>> = Mutex::new(HashMap::new());
    let next = Mutex::new(0usize);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let i = { let mut n = next.lock().unwrap(); let i = *n; *n += 1; i };
                let Some((op, mode, path)) = jobs.get(i) else { break };
                let r = run_file(path);
                results.lock().unwrap().insert((*op, *mode), r);
            });
        }
    });
    let results = results.into_inner().unwrap();

    // Report: one line per opcode, then totals per instruction family.
    let mut families: Vec<(&str, usize, usize, usize)> = Vec::new();
    let (mut total, mut state_pass, mut bus_pass) = (0, 0, 0);
    let mut failures = Vec::new();
    println!("\nop  name   emulation(state/bus/total)   native(state/bus/total)");
    for op in 0..=255u8 {
        let e = results.get(&(op, "e")).cloned().unwrap_or_default();
        let n = results.get(&(op, "n")).cloned().unwrap_or_default();
        if e.total + n.total == 0 { continue; }
        let name = MNEMONICS[op as usize];
        println!("{op:02x}  {name}   {:>5}/{:>5}/{:>5}            {:>5}/{:>5}/{:>5}",
            e.state_pass, e.bus_pass, e.total, n.state_pass, n.bus_pass, n.total);
        for (mode, r) in [("e", &e), ("n", &n)] {
            total += r.total;
            state_pass += r.state_pass;
            bus_pass += r.bus_pass;
            if r.bus_pass != r.total { failures.push(format!("{op:02x}.{mode}: {}", r.first_failure)); }
        }
        let t = e.total + n.total;
        match families.iter_mut().find(|f| f.0 == name) {
            Some(f) => { f.1 += e.state_pass + n.state_pass; f.2 += e.bus_pass + n.bus_pass; f.3 += t; }
            None => families.push((name, e.state_pass + n.state_pass, e.bus_pass + n.bus_pass, t)),
        }
    }
    families.sort_by_key(|f| f.0);
    println!("\nfamily  state-pass  bus-pass  total");
    for (name, s, b, t) in &families {
        println!("{name}     {s:>8}  {b:>8}  {t:>6}");
    }
    println!("\nALL: {state_pass}/{total} right registers+memory+cycle count, {bus_pass}/{total} right on every bus cycle");
    for f in failures.iter().take(40) { println!("FAIL {f}"); }
    assert!(failures.is_empty(), "{} opcode files have failures", failures.len());
}
