//! krom's test ROMs, from `tools/fetch-test-data.sh`. They write their results on the screen,
//! made on a console.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{N64, Pad};

fn roms(folder: &Path, into: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(folder)
        .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", folder.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            roms(&path, into);
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("n64")) {
            into.push(path);
        }
    }
}

/// Has the picture drawn again as it is in memory, without what the TV does to it.
fn plain(n64: &mut N64) {
    let bus = &mut n64.bus;
    let get = |n: u32| bus.vi.read(n * 4, 0);
    let [across, down] = [(9, 12), (10, 13)].map(|(video, scale)| {
        let (video, scale) = (get(video), get(scale) & 0xFFF);
        ((video & 0x3FF).saturating_sub(video >> 16) * scale) >> 10
    });
    // No filters, and fields only if they have the lines by turns.
    let mut control = get(0) & !(1 << 16 | 1 << 3) | 3 << 8;
    if get(2) < 2 * across {
        control &= !(1 << 6);
    }
    let plain = [(0, control), (9, across), (10, down), (12, 0x400), (13, 0x400)];
    for (n, value) in plain {
        bus.vi.write(n * 4, value, 0, &mut bus.mi);
    }
    bus.vi.end_field(&bus.ram);
}

/// How often a font's letters spell a word on screen. A font has 8 x 8 pixels for each code.
fn count(n64: &N64, font: &[u8], word: &str) -> usize {
    let (picture, (width, height)) = n64.picture();
    let font: Vec<[u8; 3]> = font.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]]).collect();
    let there = |left: usize, top: usize| {
        word.bytes().enumerate().all(|(n, letter)| {
            font[letter as usize * 64..][..64].iter().enumerate().all(|(m, pixel)| {
                let at = (top + m / 8) * width + left + n * 8 + m % 8;
                picture[at][..3] == pixel[..]
            })
        })
    };
    let (right, bottom) = (width.saturating_sub(word.len() * 8 - 1), height.saturating_sub(7));
    (0..bottom).map(|y| (0..right).filter(|&x| there(x, y)).count()).sum()
}

fn run(path: &Path, frames: usize) -> N64 {
    let mut n64 = N64::new(std::fs::read(path).unwrap()).unwrap();
    // The author started them from a flash cartridge, whose menu had 64-bit addresses on.
    n64.cpu.status = 0x2410_00E0;
    n64.cpu.mode_changed();
    for _ in 0..frames {
        n64.run_frame([Some(Pad::default()), None, None, None]);
    }
    plain(&mut n64);
    n64
}

/// FNV-1a of the picture.
fn hash(n64: &N64) -> u64 {
    n64.picture().0.iter().flatten().fold(0xCBF2_9CE4_8422_2325, |hash, &byte| {
        (hash ^ byte as u64).wrapping_mul(0x100_0000_01B3)
    })
}

/// Runs a ROM long enough for its results: how many it passed, how many it failed, and a hash of
/// the picture.
fn results(path: &Path) -> (usize, usize, u64) {
    let n64 = run(path, 120);
    let font = |name: &str| std::fs::read(path.with_file_name(name)).unwrap();
    let pass = count(&n64, &font("FontGreen8x8.bin"), "PASS");
    (pass, count(&n64, &font("FontRed8x8.bin"), "FAIL"), hash(&n64))
}

/// What `f` makes of every ROM of a folder but some, by their names.
fn each<T: Send>(
    folder: &str,
    but: &[&str],
    f: impl Fn(&Path) -> T + Sync,
) -> Vec<(PathBuf, T)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/n64").join(folder);
    let mut all = Vec::new();
    roms(&root, &mut all);
    all.retain(|path| !but.iter().any(|name| path.to_string_lossy().contains(name)));
    all.sort();
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get()) {
            scope.spawn(|| {
                while let Some(path) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = f(path);
                    let name = path.strip_prefix(&root).unwrap().to_path_buf();
                    done.lock().unwrap().push((name, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by(|a, b| a.0.cmp(&b.0));
    done
}

/// Runs every ROM of a folder but some: the passes in all, and a hash of what those show that
/// give no verdict. None may fail.
fn run_all(folder: &str, but: &[&str]) -> (usize, u64) {
    let mut passes = 0;
    let mut wrong = Vec::new();
    // Those that give no verdict show numbers only. Compared with the author's own pictures of
    // them (the .png files) when this was taken.
    let mut silent = 0_u64;
    for (name, (pass, fail, hash)) in each(folder, but, results) {
        passes += pass;
        if fail != 0 {
            wrong.push((name, pass, fail));
        }
        if pass == 0 {
            silent = silent.rotate_left(1) ^ hash;
        }
    }
    assert!(wrong.is_empty(), "(ROM, passed, failed): {wrong:#?}");
    (passes, silent)
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn cpu() {
    // The timing tests want to the last one how many instructions a console got done in a field.
    assert_eq!(run_all("CPUTest", &["TIMING"]), (1661, 0xB5FA_22D6_1B1B_1513));
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn rsp() {
    // XBUS shows a picture and no verdict. The rest run codes without a use, whose sums on a
    // console have something of the instructions right before in them; nemu64-test has them
    // without.
    let but = ["XBUS", "V073", "VACC", "VEXTN", "VEXTQ", "VEXTT", "VSAC"];
    assert_eq!(run_all("RSPTest", &but), (614, 0));
}

/// Those were compared with the author's own pictures (the .png files) when this was taken: all
/// alike but the ones whose picture is of an older version, or of another moment.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn rdp() {
    let pictures = each("RDP", &[], |path| hash(&run(path, 40)));
    let all = pictures.iter().fold(0_u64, |all, (_, hash)| all.rotate_left(1) ^ hash);
    assert_eq!((pictures.len(), all), (127, 0xA9B2_B9BD_1BE5_5896));
}
