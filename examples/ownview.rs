//! Netplay own-view harness: plays a game with scripted buttons on both controllers,
//! saving pictures along the way (no window, no sound).
//!
//!   cargo run --release --example ownview -- <rom> [--frames N] [--every K] [--out DIR]
//!         [--view P] [--modes-at F] [--hash]
//!
//!   MODE7_PADS="b@300,2:b@400-405"   buttons ("2:" = controller 2)
//!   --view P      also run player P's own view (1-2) and save it next to each picture
//!   --modes-at F  print which BG mode each picture row used at frame F (repeatable)
//!   --hash        print a hash of the whole console every frame

use mode7::cart::Cart;
use mode7::ownview::{self, Game, PadScript};
use mode7::snes::Snes;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut rom, mut frames, mut every, mut out) = (None, 600u64, 0u64, PathBuf::from("."));
    let (mut view, mut modes_at, mut hash) = (None::<usize>, Vec::<u64>::new(), false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].clone();
        let mut val = || {
            i += 1;
            args[i].clone()
        };
        match a.as_str() {
            "--frames" => frames = val().parse().unwrap(),
            "--every" => every = val().parse().unwrap(),
            "--out" => out = PathBuf::from(val()),
            "--view" => view = Some(val().parse().unwrap()),
            "--modes-at" => modes_at.push(val().parse().unwrap()),
            "--hash" => hash = true,
            _ => rom = Some(PathBuf::from(&a)),
        }
        i += 1;
    }
    let rom = rom.expect("usage: ownview <rom> ...");
    std::fs::create_dir_all(&out).unwrap();
    let script = PadScript::parse(&std::env::var("MODE7_PADS").unwrap_or_default()).unwrap_or_else(|e| {
        eprintln!("MODE7_PADS: {e}");
        std::process::exit(2);
    });
    let mut snes = Snes::new(Cart::load(&rom).unwrap());
    let game = Game::for_snes(&snes).expect("no own-view table entry for this game");
    // Always watch (player 1 unless --view), to see the row modes.
    let own = ownview::attach(&mut snes, game, view.unwrap_or(1) - 1);
    let t0 = std::time::Instant::now();
    for f in 0..frames {
        script.apply(f, &mut snes.bus.joy);
        snes.run_frame();
        snes.take_samples();
        if hash {
            println!("{f} {:016X}", ownview::state_hash(&mut snes));
        }
        let o = own.lock().unwrap();
        if modes_at.contains(&f) {
            // Runs of rows with the same mode: "0-15:1 16-111:7 ..."
            let mut runs = Vec::new();
            let m = o.modes();
            let mut start = 0;
            for r in 1..=m.len() {
                if r == m.len() || m[r] != m[start] {
                    runs.push(format!("{start}-{}:{}", r - 1, m[start].map_or("-".into(), |v| v.to_string())));
                    start = r;
                }
            }
            println!("frame {f} split={} rows {}", o.split(), runs.join(" "));
        }
        if every > 0 && f % every == 0 || f + 1 == frames {
            let (w, h) = snes.bus.ppu.frame_size();
            mode7::png::write_image(&out.join(format!("f{f:05}.png")), w, h, &snes.bus.ppu.frame_rgb()).unwrap();
            if let (Some(p), Some((w, h, rgb))) = (view, o.picture()) {
                mode7::png::write_image(&out.join(format!("f{f:05}_p{p}.png")), w, h, &rgb).unwrap();
            }
        }
    }
    eprintln!("{frames} frames in {:.1}s", t0.elapsed().as_secs_f64());
}
