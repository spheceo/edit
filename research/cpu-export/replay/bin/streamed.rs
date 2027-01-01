#[cfg(peak_guard)]
mod crest;
// Offline AAC block encoder and join verification.
use std::env;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const UNIT: usize = 1024;
const CONTEXT: usize = 2 * UNIT;
const PAIR: usize = 8;
const MAX_SAMPLES: usize = 2813 * UNIT;
const PREFIX: &[&str] = &[
    "-hide_banner",
    "-loglevel",
    "error",
    "-f",
    "f32le",
    "-ar",
    "48000",
    "-ac",
    "2",
    "-i",
    "pipe:0",
];
const SUFFIX: &[&str] = &["-c:a", "aac", "-b:a", "320000", "-f", "adts", "pipe:1"];
fn pipe(cmd: &mut Command, data: &[u8]) -> Vec<u8> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("study process");
    let mut input = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(data));
        let output = child.wait_with_output().expect("child output");
        let wrote = writer.join().unwrap();
        assert!(
            output.status.success(),
            "study subprocess failed: {:?}",
            output.status
        );
        wrote.expect("sending all samples");
        output.stdout
    })
}

fn sha(data: &[u8]) -> String {
    let value = pipe(&mut Command::new("sha256sum"), data);
    assert!(value.len() > 64 && value[..64].iter().all(u8::is_ascii_hexdigit));
    String::from_utf8(value[..64].to_vec()).unwrap()
}

// A normal block supplies 2 leading packets, 1 packet of encoder delay,
// the requested packets, and the last 2 packets of context. Only the first
// block retains one additional packet and trims it via the MP4 edit list.
fn fingerprints(bytes: &[u8], pairs: usize) -> (String, String) {
    let mut table = Vec::new();
    let mut data = Vec::with_capacity(bytes.len());
    let mut p = 0;
    while p < bytes.len() {
        let h = &bytes[p..p + 7];
        assert!(h[0] == 255 && h[1] & 0xf7 == 0xf1 && h[6] & 3 == 0);
        let n = ((h[3] as usize & 3) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
        assert!(n > 7 && p + n <= bytes.len());
        table.push(data.len());
        data.extend_from_slice(&bytes[p + 7..p + n]);
        p += n;
    }
    let stop = 3 + pairs.div_ceil(UNIT);
    assert_eq!(table.len(), stop + 2);
    (
        sha(&data[table[3]..table[stop]]),
        sha(&data[table[2]..table[stop]]),
    )
}

fn measure(reference: &[u8], decoded: &[u8]) -> (f64, usize, f64) {
    assert_eq!(reference.len(), decoded.len());
    assert!(reference.len() % PAIR == 0 && !reference.is_empty());
    let mut maximum = 0.0;
    let mut index = 0;
    let mut total = 0.0;
    for (i, (source, output)) in reference
        .chunks(UNIT * PAIR)
        .zip(decoded.chunks(UNIT * PAIR))
        .enumerate()
    {
        let mut ss = 0f64;
        for (x, y) in source.chunks_exact(4).zip(output.chunks_exact(4)) {
            let a = f32::from_le_bytes(x.try_into().unwrap());
            let b = f32::from_le_bytes(y.try_into().unwrap());
            let d = a - b;
            ss += f64::from(d * d);
        }
        assert!(ss.is_finite());
        total += ss;
        let mse = ss / (source.len() / 4) as f64;
        if mse > maximum {
            maximum = mse;
            index = i;
        }
    }
    (maximum, index, total)
}

// Independent ADTS frame checks and local packet repairs in the research worker.
// AAC-LC only. A packet's overlapped inverse transform also affects the next one.
// Always decode both splices, and keep the original if either splice makes the
// peak larger. These checks measure a waveform difference, not audibility.
const BYTES: usize = UNIT * PAIR;
const SIDE: usize = 32;
const TARGET: f64 = 0.000251188643150958;
const PRIMARY: &[&str] = &["-aac_coder", "fast", "-q:a", "3.7"];
const SOFT: &[&str] = &["-aac_tns", "0", "-aac_pns", "0", "-b:a", "384000"];
const HEAVY: &[&str] = &["-aac_tns", "0", "-aac_pns", "0", "-b:a", "480000"];
const BACKUP: &[&str] = &[
    "-aac_coder",
    "fast",
    "-aac_is",
    "0",
    "-aac_ms",
    "0",
    "-aac_tns",
    "0",
    "-aac_pns",
    "0",
    "-q:a",
    "4.6",
];
fn encode(exe: &PathBuf, pcm: &[u8], settings: &[&str]) -> Vec<u8> {
    pipe(
        Command::new(exe)
            .args(PREFIX)
            .args(&SUFFIX[..2])
            .args(settings)
            .args(&SUFFIX[4..]),
        pcm,
    )
}
fn decode(exe: &PathBuf, adu: &[u8]) -> Vec<u8> {
    pipe(
        Command::new(exe).args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-xerror",
            "-threads",
            "1",
            "-f",
            "aac",
            "-i",
            "pipe:0",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "f32le",
            "pipe:1",
        ]),
        adu,
    )
}
fn positions(bytes: &[u8]) -> Vec<usize> {
    let mut offsets = vec![0];
    let mut a = 0;
    while a < bytes.len() {
        let h = &bytes[a..a + 7];
        assert!(
            h[0] == 255
                && h[1] & 0xf7 == 0xf1
                && h[6] & 3 == 0
                && h[2] >> 6 == 1
                && (h[2] >> 2) & 15 == 3
        );
        let len = ((h[3] as usize & 3) << 11) | ((h[4] as usize) << 3) | ((h[5] as usize) >> 5);
        assert!(len > 7 && a + len <= bytes.len());
        a += len;
        offsets.push(a);
    }
    offsets
}
fn packet_id(bytes: &[u8], index: &[usize], begin: usize, end: usize) -> String {
    let mut buf = Vec::with_capacity(index[end] - index[begin]);
    for i in begin..end {
        buf.extend_from_slice(&bytes[index[i] + 7..index[i + 1]]);
    }
    sha(&buf)
}
fn score(exe: &PathBuf, bytes: &[u8], lead: usize, src: &[u8]) -> (f64, usize, f64) {
    let dec = decode(exe, bytes);
    let start = lead * BYTES;
    measure(src, &dec[start..start + src.len()])
}
fn low(src: &[u8], a: usize, b: usize) -> usize {
    let mut best = a;
    let mut value = f64::MAX;
    for j in a..=b {
        let buf = &src[(j - 1) * BYTES..(j + 1) * BYTES];
        let level = buf
            .chunks_exact(4)
            .map(|p| {
                let v = f32::from_le_bytes(p.try_into().unwrap());
                f64::from(v * v)
            })
            .sum::<f64>();
        if level < value {
            value = level;
            best = j;
        }
    }
    best
}
// Address isolated incidents in small multiples of 1024 pairs. A particularly
// loud packet can make the surrounding window change. Accept a patch only after
// decoding it with enough of the actual coded audio on *both* sides.
fn patch(
    exe: &PathBuf,
    src: &[u8],
    lead: usize,
    data: &[u8],
    focus: usize,
    old: f64,
    tries: &mut usize,
) -> Option<Vec<u8>> {
    let n = src.len() / BYTES;
    if focus < 6 || focus + 7 >= n {
        return None;
    }
    let at = positions(data);
    assert!(at.len() > lead + n);
    let mut best = old;
    let mut improved = None;
    for width in [12, 24, 5] {
        let start = low(src, focus.saturating_sub(width).max(3), focus - 2);
        let end = low(src, focus + 3, (focus + width + 1).min(n - 3));
        let samples = &src[(start - 2) * BYTES..(end + 2) * BYTES];
        let check = &src[(start - 1) * BYTES..(end + 2) * BYTES];
        let head = lead + start;
        let tail = lead + end;
        for setting in [SOFT, HEAVY, BACKUP] {
            *tries += 1;
            let candidate = encode(exe, samples, setting);
            let spans = positions(&candidate);
            assert_eq!(spans.len(), end - start + 6);
            let region = &candidate[spans[3]..spans[3 + end - start]];
            let checked = [
                &data[at[head - 3]..at[head]],
                region,
                &data[at[tail]..at[tail + 2]],
            ]
            .concat();
            let (err, _, _) = score(exe, &checked, 2, check);
            if err < best {
                best = err;
                improved = Some([&data[..at[head]], region, &data[at[tail]..]].concat());
                if best <= TARGET {
                    return improved;
                }
            }
        }
    }
    improved
}
fn repair(
    exe: &PathBuf,
    src: &[u8],
    mut data: Vec<u8>,
    lead: usize,
    block: bool,
) -> (
    Vec<u8>,
    (f64, usize, f64),
    (f64, usize, f64),
    usize,
    &'static str,
) {
    let first = score(exe, &data, lead, src);
    let mut best = first;
    let mut attempts = 0;
    let mut mode = "q37";
    let mut last = usize::MAX;
    for _ in 0..5 {
        if best.0 <= TARGET || best.1 == last {
            break;
        }
        last = best.1;
        let Some(candidate) = patch(exe, src, lead, &data, best.1, best.0, &mut attempts) else {
            break;
        };
        let test = score(exe, &candidate, lead, src);
        if test.0 >= best.0 {
            break;
        }
        best = test;
        data = candidate;
        mode = if block { "packet" } else { "bridge" };
    }
    (data, first, best, attempts, mode)
}
fn make(exe: &PathBuf, logs: &PathBuf) {
    let bound = (MAX_SAMPLES + 2 * CONTEXT) * PAIR;
    let mut raw = Vec::new();
    std::io::stdin()
        .take((bound + 1) as u64)
        .read_to_end(&mut raw)
        .unwrap();
    assert!(raw.len() > 2 * CONTEXT * PAIR && raw.len() <= bound && raw.len() % PAIR == 0);

    #[cfg(peak_guard)]
    let (before, hits, adjusted, high, low, shape_s, span, margin) = {
        let before = sha(&raw[CONTEXT * PAIR..raw.len() - CONTEXT * PAIR]);
        let began = std::time::Instant::now();
        let margin = env::var("STUDY_CREST")
            .unwrap_or("145".to_string())
            .parse::<u32>()
            .unwrap();
        let span = env::var("STUDY_CREST_SPAN")
            .unwrap_or("48".to_string())
            .parse::<usize>()
            .unwrap();
        assert!((105..=180).contains(&margin) && (8..=256).contains(&span));
        let limit = 10f32.powf(-(margin as f32) / 2000.);
        let kernel = crest::Kernel::new(exe);
        let (hits, adjusted, high, low) = kernel.shape(&mut raw, limit, span);
        let shape_s = began.elapsed().as_secs_f64();
        (before, hits, adjusted, high, low, shape_s, span, margin)
    };
    let source = &raw[CONTEXT * PAIR..raw.len() - CONTEXT * PAIR];
    let samples = source.len() / PAIR;
    let data = encode(exe, &raw, PRIMARY);
    let (mut data, first, mut best, mut tries, mut chosen) = repair(exe, source, data, 3, true);
    let mut records = vec![("q37", first)];
    if tries > 0 {
        records.push((chosen, best));
    }
    if best.0 > TARGET {
        for (name, setting) in [
            ("ordinary384", SOFT),
            ("ordinary480", HEAVY),
            ("quality46", BACKUP),
        ] {
            let alt = encode(exe, &raw, setting);
            let test = score(exe, &alt, 3, source);
            tries += 1;
            records.push((name, test));
            if test.0 < best.0 {
                best = test;
                data = alt;
                chosen = name;
            }
            if best.0 <= TARGET {
                break;
            }
        }
    }
    let records: Vec<_> = records
        .iter()
        .map(|(k, (q, i, sum))| {
            format!(r#"{{"coder":"{k}","max_ms":{q:.16e},"index":{i},"sum":{sum:.16e}}}"#)
        })
        .collect();
    let (body, leading) = fingerprints(&data, samples);
    let sid = sha(source);
    let prefix = format!("{body}-{}-{}", samples, std::process::id());
    let f32_len = (SIDE * BYTES).min(source.len());

    #[cfg(peak_guard)]
    {
        let mut record = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(logs.join(format!("{prefix}.crest")))
            .unwrap();
        writeln!(record,"{{\"before\":\"{before}\",\"after\":\"{sid}\",\"hits\":{hits},\"adjusted\":{adjusted},\"high\":{high},\"low\":{low},\"shape_s\":{shape_s},\"span\":{span},\"margin\":{margin}}}").unwrap();
        record.sync_data().unwrap();
    }
    let mut edge = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(logs.join(format!("{prefix}.edges")))
        .unwrap();
    edge.write_all(&source[..f32_len]).unwrap();
    edge.write_all(&source[source.len() - f32_len..]).unwrap();
    edge.sync_data().unwrap();
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(logs.join(format!("{prefix}.json")))
        .unwrap();
    writeln!(file,r#"{{"samples":{samples},"pcm":"{sid}","body":"{body}","leading":"{leading}","coder":"{chosen}","attempts":[{}],"extra_encodes":{tries}}}"#,records.join(",")).unwrap();
    file.sync_data().unwrap();
    std::io::stdout().write_all(&data).unwrap();
}

// The first attempt held the complete compressed track and its replacement.
// This version holds just two adjacent minutes plus their short PCM borders.
// It emits the previous minute as soon as both its joins have been checked.
struct Block {
    samples: usize,
    id: String,
    coded: Vec<u8>,
    edge: Vec<u8>,
}
fn adts_group(reader: &mut impl Read, count: usize) -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..count {
        let mut header = [0; 7];
        match reader.read(&mut header[..1]).unwrap() {
            0 => break,
            1 => reader.read_exact(&mut header[1..]).unwrap(),
            _ => unreachable!(),
        }
        assert_eq!(header[0], 255);
        assert_eq!(header[1] & 0xf7, 0xf1);
        let bytes = ((header[3] as usize & 3) << 11)
            | ((header[4] as usize) << 3)
            | ((header[5] as usize) >> 5);
        assert!(bytes > 7 && bytes < 8192);
        let first = data.len();
        data.extend_from_slice(&header);
        data.resize(first + bytes, 0);
        reader.read_exact(&mut data[first + 7..]).unwrap();
    }
    data
}
fn emit(b: Block, i: usize, writer: &mut impl Write, record: &mut impl Write) {
    let offsets = positions(&b.coded);
    let k = offsets.len() - 1;
    let lead = usize::from(i == 0);
    assert_eq!(k, lead + b.samples.div_ceil(UNIT));
    let body = packet_id(&b.coded, &offsets, lead, k);
    let first = if i == 0 {
        packet_id(&b.coded, &offsets, 0, k)
    } else {
        String::new()
    };
    writeln!(record, "{i},{},{body},{first}", b.id).unwrap();
    writer.write_all(&b.coded).unwrap();
}
fn assemble(exe: &PathBuf, logs: &PathBuf, mut reader: impl Read, mut writer: impl Write) {
    let mut catalog = std::collections::HashMap::new();
    for item in std::fs::read_dir(logs).unwrap() {
        let path = item.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("edges") {
            continue;
        }
        let mut key = path.file_stem().unwrap().to_str().unwrap().split('-');
        let id = key.next().unwrap().to_owned();
        let n: usize = key.next().unwrap().parse().unwrap();
        catalog.insert(id, (n, path));
    }
    let mut notes = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(logs.join("joins.csv"))
        .unwrap();
    writeln!(notes, "join,before_ms,after_ms,tries,changed").unwrap();
    let mut record = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(logs.join("packet-identities.csv"))
        .unwrap();
    writeln!(record, "part,old_body,body,leading").unwrap();
    let mut previous: Option<Block> = None;
    let mut k = 0;
    loop {
        let lead = usize::from(k == 0);
        let coded = adts_group(&mut reader, MAX_SAMPLES / UNIT + lead);
        if coded.is_empty() {
            break;
        }
        let right = positions(&coded);
        let count = right.len() - 1;
        assert!(count > lead);
        let id = packet_id(&coded, &right, lead, count);
        let (samples, p) = catalog.get(&id).expect("missing measured input");
        assert_eq!(samples.div_ceil(UNIT), count - lead);
        let edge = std::fs::read(p).unwrap();
        assert_eq!(edge.len(), 2 * (samples * PAIR).min(SIDE * BYTES));
        let mut next = Block {
            samples: *samples,
            id,
            coded,
            edge,
        };
        if let Some(mut prev) = previous.take() {
            assert_eq!(prev.samples, MAX_SAMPLES);
            let left = positions(&prev.coded);
            let head = left[left.len() - 1 - SIDE - 3];
            let tail = right[SIDE.min(count)];
            let src = [
                &prev.edge[SIDE * BYTES..],
                &next.edge[..next.edge.len() / 2],
            ]
            .concat();
            let fragment = [&prev.coded[head..], &next.coded[..tail]].concat();
            let (made, first, best, tries, _) = repair(exe, &src, fragment.clone(), 3, false);
            let changed = fragment != made;
            writeln!(
                notes,
                "{k},{:.16e},{:.16e},{tries},{}",
                first.0,
                best.0,
                u8::from(changed)
            )
            .unwrap();
            if changed {
                let at = positions(&made);
                assert_eq!(at.len(), SIDE + 3 + SIDE.min(count) + 1);
                let boundary = at[SIDE + 3];
                prev.coded.truncate(head);
                prev.coded.extend_from_slice(&made[..boundary]);
                next.coded = [&made[boundary..], &next.coded[tail..]].concat();
            }
            emit(prev, k - 1, &mut writer, &mut record);
        }
        previous = Some(next);
        k += 1;
    }
    assert!(k > 0);
    emit(previous.unwrap(), k - 1, &mut writer, &mut record);
    writer.flush().unwrap();
}
fn join(exe: &PathBuf, logs: &PathBuf, mut args: Vec<String>) {
    let pos = args.iter().position(|x| x == "-i").unwrap() + 1;
    let file = std::mem::replace(&mut args[pos], "pipe:0".into());
    let input: Box<dyn Read> = if file == "pipe:0" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(file).unwrap())
    };
    let mut mux = Command::new(exe)
        .args(&args)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let writer = mux.stdin.take().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assemble(
            exe,
            logs,
            std::io::BufReader::with_capacity(262144, input),
            writer,
        );
    }));
    if let Err(reason) = outcome {
        let _ = mux.kill();
        let _ = mux.wait();
        std::panic::resume_unwind(reason)
    }
    assert!(mux.wait().unwrap().success());
}
#[test]
fn preserve_packet_boundaries_in_two_reads() {
    let packet = [255, 241, 76, 128, 1, 0, 252, 0u8];
    let raw = packet.repeat(5);
    let mut r = raw.as_slice();
    assert_eq!(adts_group(&mut r, 2), packet.repeat(2));
    assert_eq!(adts_group(&mut r, 4), packet.repeat(3));
    assert!(adts_group(&mut r, 1).is_empty());
}
#[test]
fn refuse_a_truncated_final_packet() {
    let bad = [255, 241, 76, 128, 1, 0, 252];
    assert!(std::panic::catch_unwind(|| adts_group(&mut bad.as_slice(), 1)).is_err());
}

fn main() {
    let exe = PathBuf::from(env::var_os("STUDY_RELEASE_FFMPEG").unwrap());
    assert!(exe.is_absolute() && exe.is_file());
    let args: Vec<String> = env::args().skip(1).collect();
    if args == [PREFIX, SUFFIX].concat() {
        let logs = PathBuf::from(env::var_os("STUDY_AAC_LOG").unwrap());
        make(&exe, &logs);
    } else if args.iter().any(|x| x == "-itsoffset")
        && args.windows(2).any(|a| a == ["-f", "aac"])
        && args.windows(2).any(|a| a == ["-c:a", "copy"])
    {
        let logs = PathBuf::from(env::var_os("STUDY_AAC_LOG").unwrap());
        join(&exe, &logs, args);
    } else {
        assert!(!args.iter().any(|v| v == "adts") || !args.iter().any(|v| v == "f32le"));
        let err = Command::new(exe).args(&args).exec();
        panic!("delegating to release: {err}");
    }
}

#[cfg(test)]
mod across_tests {
    use super::*;
    #[test]
    fn visit_each_aac_lc_packet_on_its_own_clock() {
        let mut raw = Vec::new();
        let mut offsets = vec![0];
        for n in [8usize, 96, 800, 2047, 4096, 8191] {
            let mut packet = vec![
                0xff,
                0xf1,
                0x4c,
                0x80 | ((n >> 11) as u8),
                (n >> 3) as u8,
                ((n & 7) << 5) as u8 | 31,
                252,
            ];
            packet.resize(n, 3);
            raw.extend(packet);
            offsets.push(raw.len());
        }
        assert_eq!(positions(&raw), offsets);
        raw.pop();
        assert!(std::panic::catch_unwind(|| positions(&raw)).is_err());
    }
    #[test]
    fn reject_unexpected_clock_or_profile() {
        for x in [0x50, 0x8c, 0x48] {
            let raw = [255, 241, x, 128, 1, 0, 252, 0];
            assert!(std::panic::catch_unwind(|| positions(&raw)).is_err());
        }
    }
    #[test]
    fn quietest_point_uses_both_neighbour_packets() {
        let mut raw = Vec::new();
        for value in [0.0f32, 0.8, 0.7, 0.2, 0.4, 0.3, 0.4, 0.4, 0.] {
            for _ in 0..2 * UNIT {
                raw.extend(value.to_le_bytes());
            }
        }
        assert_eq!(low(&raw, 1, 7), 4);
        assert_eq!(low(&raw, 1, 8), 8);
    }
}

#[test]
fn measurement_includes_last_partial_window() {
    let mut x = vec![0u8; (UNIT + 1) * PAIR];
    let y = x.clone();
    x[UNIT * PAIR..UNIT * PAIR + 4].copy_from_slice(&0.25f32.to_le_bytes());
    assert_eq!(measure(&x, &y), (0.03125, 1, 0.0625));
    assert_eq!(measure(&x, &x), (0., 0, 0.));
}

#[test]
#[should_panic]
fn measurement_rejects_invalid_input() {
    let x = f32::NAN.to_le_bytes().repeat(2);
    measure(&x, &x);
}
