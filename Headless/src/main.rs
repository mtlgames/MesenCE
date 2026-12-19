//! mesen-headless: run a SNES/GBA ROM in the Mesen core with no window, audio, .NET or extra threads.
//!
//!   mesen-headless ROM --out DIR [--saves DIR] [--timeout S]
//!       [--route FILE] [--frames N] [--shot-every N] [--shots 120,600] [--state-in S] [--state-out S]
//!       [--state-every N] [--mash N] [--mash-hold N] [--mash-key K]
//!   mesen-headless ROM --out DIR --lua SCRIPT [--state-in S] [--saves DIR] [--timeout S]
//!
//! Native driver (no --lua): the same run as translate-retro-game's mesen_lib.lua driver, without the debugger:
//! route lines "N buttons" ("-" = none, "a+start"), DIR/fNNNNNN.png shots, DIR/final.png, DIR/sNNNNNN.mss states,
//! DIR/log.txt "final frame N". Stops at --frames, else when the route ends.
//! --lua: the script drives everything (Mesen's Lua API) and ends the run with emu.stop(code), the exit code.
//! Battery saves go to --saves (default DIR); firmware (gba_bios.bin) is read from <exe dir>/Firmware.
//! Exit: 0 ok, 2 error, 124 timeout.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{env, fs, process, thread};

extern "C" {
    fn mh_init(home: *const c_char, saves: *const c_char, firmware: *const c_char);
    fn mh_load_rom(path: *const c_char) -> bool;
    fn mh_on_poll(cb: extern "C" fn());
    fn mh_pad(spec: *const c_char) -> bool;
    fn mh_run_frame() -> bool;
    fn mh_stop_code() -> i32;
    fn mh_frame_count() -> u32;
    fn mh_shot(path: *const c_char) -> bool;
    fn mh_save_state(path: *const c_char) -> bool;
    fn mh_load_state(path: *const c_char) -> bool;
    fn mh_load_script(path: *const c_char, dir: *const c_char, content: *const c_char) -> i32;
    fn mh_release();
}

fn c(s: impl AsRef<str>) -> CString {
    CString::new(s.as_ref()).unwrap_or_else(|_| fail("NUL in an argument"))
}

fn fail(msg: impl std::fmt::Display) -> ! {
    println!("error: {msg}");
    process::exit(2)
}

/// Input state the poll callback reads: route queue, then --mash presses once it ends.
struct Pad {
    queue: VecDeque<(u32, String)>,
    base: u32,
    frame: i64,
    mash: i64,
    hold: i64,
    key: String,
    mash_at: i64,
    mash_n: i64,
    bad: Option<String>,
}

thread_local! {
    static PAD: RefCell<Pad> = RefCell::new(Pad { queue: VecDeque::new(), base: 0, frame: 0, mash: 0, hold: 6, key: "a".into(),
        mash_at: i64::MIN / 2, mash_n: 0, bad: None });
}

impl Pad {
    /// Frames ended since the run began, and the route advanced to match. mesen_lib counted and advanced at the
    /// EndFrame event, which comes before the end-of-frame input poll: a poll must see that frame already counted.
    fn sync(&mut self) -> i64 {
        let now = unsafe { mh_frame_count() }.wrapping_sub(self.base) as i64;
        while self.frame < now {
            self.frame += 1;
            if let Some(q) = self.queue.front_mut() {
                q.0 = q.0.saturating_sub(1);
                if q.0 == 0 {
                    self.queue.pop_front();
                }
            }
        }
        now
    }

    /// mesen_lib's mashing(): gaps cycle MASH..MASH+3 frames so a prompt sampling input every N frames can't stay
    /// out of phase; evaluated on polls only, as Lua's inputPolled did.
    fn mashing(&mut self) -> bool {
        let n = self.frame;
        if n - self.mash_at >= self.mash + self.mash_n % 4 {
            self.mash_at = n;
            self.mash_n += 1;
        }
        n - self.mash_at < self.hold
    }

    fn spec(&mut self) -> String {
        if let Some((_, s)) = self.queue.front() {
            s.clone()
        } else if self.mash > 0 && self.mashing() {
            self.key.clone()
        } else {
            "-".into()
        }
    }
}

extern "C" fn on_poll() {
    PAD.with(|p| {
        let mut p = p.borrow_mut();
        p.sync();
        let spec = p.spec();
        if !unsafe { mh_pad(c(&spec).as_ptr()) } && p.bad.is_none() {
            p.bad = Some(spec);
        }
    });
}

fn read_route(path: &str) -> VecDeque<(u32, String)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| fail(format!("{path}: {e}")));
    let mut steps = VecDeque::new();
    for line in text.lines() {
        let l = line.split('#').next().unwrap().trim();
        if l.is_empty() {
            continue;
        }
        let mut it = l.split_whitespace();
        match (it.next().and_then(|n| n.parse().ok()), it.next(), it.next()) {
            (Some(n), Some(spec), None) => steps.push_back((n, spec.to_string())),
            _ => fail(format!("bad route line: {line}")),
        }
    }
    steps
}

static TIMED_OUT: AtomicBool = AtomicBool::new(false);

fn main() {
    let mut rom = None;
    let mut opt: HashMap<String, String> = HashMap::new();
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        if let Some(k) = a.strip_prefix("--") {
            let (k, v) = match k.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (k.to_string(), args.next().unwrap_or_else(|| fail(format!("--{k} needs a value")))),
            };
            opt.insert(k, v);
        } else if rom.replace(a).is_some() {
            fail("one ROM only");
        }
    }
    let rom = rom.unwrap_or_else(|| fail("usage: mesen-headless ROM --out DIR [options] (see src/main.rs)"));
    let num = |k: &str| -> Option<i64> {
        opt.get(k).map(|v| v.parse().unwrap_or_else(|_| fail(format!("--{k} {v}: not a number"))))
    };
    let out = PathBuf::from(opt.get("out").unwrap_or_else(|| fail("--out DIR is required")));
    fs::create_dir_all(&out).unwrap_or_else(|e| fail(format!("{}: {e}", out.display())));
    let saves = opt.get("saves").map(PathBuf::from).unwrap_or_else(|| out.clone());
    let exe = env::current_exe().unwrap_or_default();
    let firmware = exe.parent().unwrap_or(Path::new(".")).join("Firmware");
    let o = |p: &Path| p.to_string_lossy().into_owned();

    if let Some(t) = num("timeout") {
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(t.max(1) as u64));
            TIMED_OUT.store(true, Ordering::SeqCst);
            thread::sleep(Duration::from_secs(15)); // stuck inside a frame (a script loop): give up on the battery save
            process::exit(124);
        });
    }

    unsafe {
        mh_init(c(o(&out)).as_ptr(), c(o(&saves)).as_ptr(), c(o(&firmware)).as_ptr());
        if !mh_load_rom(c(&rom).as_ptr()) {
            fail(format!("{rom}: could not load"));
        }
    }

    // Before the first frame, also for --lua (mesen_lib then skips its exec-hook load): same frames and states
    if let Some(s) = opt.get("state-in") {
        if !unsafe { mh_load_state(c(s).as_ptr()) } {
            fail(format!("{s}: savestate did not load"));
        }
    }
    let code = if let Some(script) = opt.get("lua") {
        let content = fs::read_to_string(script).unwrap_or_else(|e| fail(format!("{script}: {e}")));
        let dir = Path::new(script).parent().map(|d| format!("{}/", d.display())).unwrap_or_default();
        if unsafe { mh_load_script(c(script).as_ptr(), c(dir).as_ptr(), c(content).as_ptr()) } < 0 {
            fail(format!("{script}: the Lua script did not load"));
        }
        loop {
            if unsafe { mh_run_frame() } {
                break unsafe { mh_stop_code() };
            }
            if TIMED_OUT.load(Ordering::SeqCst) {
                break 124;
            }
        }
    } else {
        drive(&opt, &out, num)
    };
    unsafe { mh_release() };
    process::exit(code);
}

/// The native driver: mesen_lib.lua's begin(), frame for frame.
fn drive(opt: &HashMap<String, String>, out: &Path, num: impl Fn(&str) -> Option<i64>) -> i32 {
    let frames = num("frames");
    let shot_every = num("shot-every").unwrap_or(0);
    let state_every = num("state-every").unwrap_or(0);
    let shots: HashSet<i64> = opt.get("shots").map_or(HashSet::new(), |s| {
        s.split(',').map(|x| x.trim().parse().unwrap_or_else(|_| fail(format!("--shots {s}")))).collect()
    });
    PAD.with(|p| {
        let mut p = p.borrow_mut();
        p.queue = opt.get("route").map(|r| read_route(r)).unwrap_or_default();
        p.mash = num("mash").unwrap_or(0);
        p.hold = num("mash-hold").unwrap_or(6);
        if let Some(k) = opt.get("mash-key") {
            p.key = k.clone();
        }
        p.base = unsafe { mh_frame_count() };
    });
    unsafe { mh_on_poll(on_poll) };
    let path = |name: String| c(out.join(name).to_string_lossy());
    let mut n: i64;
    loop {
        unsafe { mh_run_frame() };
        let route_done;
        (n, route_done) = PAD.with(|p| {
            let mut p = p.borrow_mut();
            if let Some(bad) = p.bad.take() {
                fail(format!("unknown button in \"{bad}\" (port 1 has a b x y l r up down left right start select on SNES)"));
            }
            (p.sync(), p.queue.is_empty())
        });
        if (shot_every > 0 && n % shot_every == 0) || shots.contains(&n) {
            unsafe { mh_shot(path(format!("f{n:06}.png")).as_ptr()) };
        }
        if state_every > 0 && n % state_every == 0 {
            unsafe { mh_save_state(path(format!("s{n:06}.mss")).as_ptr()) };
        }
        if frames.map_or(route_done, |f| n >= f) {
            break;
        }
        if TIMED_OUT.load(Ordering::SeqCst) {
            return 124;
        }
    }
    unsafe { mh_shot(path("final.png".into()).as_ptr()) };
    fs::write(out.join("log.txt"), format!("final frame {n}\n")).unwrap_or_else(|e| fail(format!("log.txt: {e}")));
    if let Some(s) = opt.get("state-out") {
        if !unsafe { mh_save_state(c(s).as_ptr()) } {
            fail(format!("{s}: could not write the savestate"));
        }
    }
    0
}
