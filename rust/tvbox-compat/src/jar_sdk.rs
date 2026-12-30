//! Minimal, generated Android Spider ABI. No Java source/compiler or app SDK is
//! needed. This is a DEX 035 file, not a JVM .class file. Only the base ABI is
//! supplied; okhttp/OkGo/third-party helper classes must come from input modules.
use sha1::{Digest, Sha1};
use std::collections::BTreeSet;

pub(crate) const SPIDER: &str = "com.github.catvod.crawler.Spider";
const BASE: &str = "Lcom/github/catvod/crawler/Spider;";
const OBJECT: &str = "Ljava/lang/Object;";
const STRING: &str = "Ljava/lang/String;";
const CONTEXT: &str = "Landroid/content/Context;";
const JSON: &str = "Lorg/json/JSONObject;";
const ERROR: &str = "Ljava/lang/UnsupportedOperationException;";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Proto {
    result: &'static str,
    args: Vec<&'static str>,
}
#[derive(Clone)]
struct Method {
    class: &'static str,
    name: &'static str,
    proto: Proto,
    flags: u32,
    body: Body,
}
#[derive(Clone, Copy)]
enum Body {
    External,
    Constructor,
    Clinit,
    Init,
    InitExt,
    Unsupported,
    Noop,
}
fn method(
    class: &'static str,
    name: &'static str,
    result: &'static str,
    args: &[&'static str],
    flags: u32,
    body: Body,
) -> Method {
    Method {
        class,
        name,
        proto: Proto {
            result,
            args: args.to_vec(),
        },
        flags,
        body,
    }
}
fn u16out(b: &mut Vec<u8>, v: usize) {
    b.extend_from_slice(&(v as u16).to_le_bytes());
}
fn u32out(b: &mut Vec<u8>, v: usize) {
    b.extend_from_slice(&(v as u32).to_le_bytes());
}
fn patch(b: &mut [u8], at: usize, v: usize) {
    b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}
fn leb(b: &mut Vec<u8>, mut v: usize) {
    loop {
        let byte = (v & 127) as u8;
        v >>= 7;
        b.push(byte | if v != 0 { 128 } else { 0 });
        if v == 0 {
            break;
        }
    }
}
fn align(b: &mut Vec<u8>) {
    while b.len() % 4 != 0 {
        b.push(0);
    }
}
fn shorty(p: &Proto) -> String {
    std::iter::once(p.result)
        .chain(p.args.iter().copied())
        .map(|t| {
            if t.starts_with('L') || t.starts_with('[') {
                'L'
            } else {
                t.chars().next().unwrap()
            }
        })
        .collect()
}

/// Bounded (one class, sixteen ABI methods) DEX generator. Base capability
/// defaults throw UnsupportedOperationException, rather than returning empty
/// success. init(Context,String) dispatches virtually to init(Context), matching
/// the original SDK; lifecycle defaults are genuinely no-ops in that SDK.
pub(crate) fn generate() -> Vec<u8> {
    use Body::*;
    let mut methods = vec![
        method(OBJECT, "<init>", "V", &[], 0, External),
        method(JSON, "<init>", "V", &[], 0, External),
        method(ERROR, "<init>", "V", &[STRING], 0, External),
        method(BASE, "<init>", "V", &[], 0x10001, Constructor),
        method(BASE, "<clinit>", "V", &[], 0x10008, Clinit),
        method(BASE, "init", "V", &[CONTEXT], 1, Init),
        method(BASE, "init", "V", &[CONTEXT, STRING], 1, InitExt),
        method(BASE, "homeContent", STRING, &["Z"], 1, Unsupported),
        method(BASE, "homeVideoContent", STRING, &[], 1, Unsupported),
        method(
            BASE,
            "categoryContent",
            STRING,
            &[STRING, STRING, "Z", "Ljava/util/HashMap;"],
            1,
            Unsupported,
        ),
        method(
            BASE,
            "detailContent",
            STRING,
            &["Ljava/util/List;"],
            1,
            Unsupported,
        ),
        method(
            BASE,
            "searchContent",
            STRING,
            &[STRING, "Z"],
            1,
            Unsupported,
        ),
        method(
            BASE,
            "playerContent",
            STRING,
            &[STRING, STRING, "Ljava/util/List;"],
            1,
            Unsupported,
        ),
        method(BASE, "liveContent", STRING, &[STRING], 1, Unsupported),
        method(BASE, "isVideoFormat", "Z", &[STRING], 1, Unsupported),
        method(BASE, "manualVideoCheck", "Z", &[], 1, Unsupported),
        method(
            BASE,
            "proxyLocal",
            "[Ljava/lang/Object;",
            &["Ljava/util/Map;"],
            1,
            Unsupported,
        ),
        method(BASE, "safeDns", "Lokhttp3/Dns;", &[], 9, Unsupported),
        method(BASE, "cancelByTag", "V", &[], 1, Noop),
        method(BASE, "destroy", "V", &[], 1, Noop),
    ];
    let fields = [("empty", JSON, 9usize), ("mContext", CONTEXT, 12usize)];
    let mut strings = BTreeSet::new();
    let mut types = BTreeSet::new();
    let mut protos = BTreeSet::new();
    for m in &methods {
        strings.insert(m.name.to_owned());
        types.insert(m.class);
        types.insert(m.proto.result);
        types.extend(m.proto.args.iter().copied());
        strings.insert(shorty(&m.proto));
        protos.insert(m.proto.clone());
    }
    for (name, typ, _) in fields {
        strings.insert(name.to_owned());
        types.insert(typ);
    }
    strings.insert("Spider SDK capability is not implemented by this source".to_owned());
    for t in &types {
        strings.insert((*t).to_owned());
    }
    let strings: Vec<_> = strings.into_iter().collect();
    let si = |s: &str| strings.binary_search_by(|x| x.as_str().cmp(s)).unwrap();
    let mut types: Vec<_> = types.into_iter().collect();
    types.sort_by_key(|s| si(s));
    let ti = |s: &str| types.iter().position(|x| *x == s).unwrap();
    let mut protos: Vec<_> = protos.into_iter().collect();
    protos.sort_by_key(|p| {
        (
            ti(p.result),
            p.args.iter().map(|s| ti(s)).collect::<Vec<_>>(),
        )
    });
    let pi = |p: &Proto| protos.iter().position(|x| x == p).unwrap();
    methods.sort_by_key(|m| (ti(m.class), si(m.name), pi(&m.proto)));
    let mi = |class: &str, name: &str, args: &[&str]| {
        methods
            .iter()
            .position(|m| m.class == class && m.name == name && m.proto.args == args)
            .unwrap()
    };
    let mut b = vec![0u8; 0x70];
    b[..8].copy_from_slice(b"dex\n035\0");
    let string_off = b.len();
    b.resize(b.len() + strings.len() * 4, 0);
    let type_off = b.len();
    for t in &types {
        u32out(&mut b, si(t));
    }
    let proto_off = b.len();
    for p in &protos {
        u32out(&mut b, si(&shorty(p)));
        u32out(&mut b, ti(p.result));
        u32out(&mut b, 0);
    }
    let field_off = b.len();
    for (n, t, _) in fields {
        u16out(&mut b, ti(BASE));
        u16out(&mut b, ti(t));
        u32out(&mut b, si(n));
    }
    let method_off = b.len();
    for m in &methods {
        u16out(&mut b, ti(m.class));
        u16out(&mut b, pi(&m.proto));
        u32out(&mut b, si(m.name));
    }
    let class_off = b.len();
    b.resize(b.len() + 32, 0);
    let data_off = b.len();
    let string_data_off = b.len();
    for (i, s) in strings.iter().enumerate() {
        let off = b.len();
        patch(&mut b, string_off + i * 4, off);
        // Every generated string is ASCII, hence also valid modified UTF-8.
        leb(&mut b, s.len());
        b.extend_from_slice(s.as_bytes());
        b.push(0);
    }
    align(&mut b);
    let type_list_off = b.len();
    let mut lists = 0;
    for (i, p) in protos.iter().enumerate() {
        if !p.args.is_empty() {
            align(&mut b);
            let off = b.len();
            patch(&mut b, proto_off + i * 12 + 8, off);
            u32out(&mut b, p.args.len());
            for t in &p.args {
                u16out(&mut b, ti(t));
            }
            lists += 1;
        }
    }
    align(&mut b);
    let code_off = b.len();
    let mut offsets = vec![0; methods.len()];
    let mut codes = 0;
    for (i, m) in methods.iter().enumerate() {
        if matches!(m.body, External) {
            continue;
        }
        align(&mut b);
        offsets[i] = b.len();
        codes += 1;
        let ins = m.proto.args.len() + usize::from(m.flags & 8 == 0);
        let (registers, outs, units) = match m.body {
            Constructor => (
                1,
                1,
                vec![0x1070, mi(OBJECT, "<init>", &[]) as u16, 0, 0x000e],
            ),
            Clinit => (
                1,
                1,
                vec![
                    0x0022,
                    ti(JSON) as u16,
                    0x1070,
                    mi(JSON, "<init>", &[]) as u16,
                    0,
                    0x0069,
                    0,
                    0x000e,
                ],
            ),
            Init => (2, 0, vec![0x0169, 1, 0x000e]), // sput-object p1,mContext
            InitExt => (
                3,
                2,
                vec![0x206e, mi(BASE, "init", &[CONTEXT]) as u16, 0x0010, 0x000e],
            ),
            Noop => (ins, 0, vec![0x000e]),
            Unsupported => (
                ins + 2,
                2,
                vec![
                    0x0022,
                    ti(ERROR) as u16,
                    0x011a,
                    si("Spider SDK capability is not implemented by this source") as u16,
                    0x2070,
                    mi(ERROR, "<init>", &[STRING]) as u16,
                    0x0010,
                    0x0027,
                ],
            ),
            External => unreachable!(),
        };
        u16out(&mut b, registers);
        u16out(&mut b, ins);
        u16out(&mut b, outs);
        u16out(&mut b, 0);
        u32out(&mut b, 0);
        u32out(&mut b, units.len());
        for unit in units {
            u16out(&mut b, unit as usize);
        }
    }
    let class_data_off = b.len();
    let direct: Vec<_> = methods
        .iter()
        .enumerate()
        .filter(|(_, m)| m.class == BASE && (m.flags & 8 != 0 || m.name == "<init>"))
        .collect();
    let virtuals: Vec<_> = methods
        .iter()
        .enumerate()
        .filter(|(_, m)| m.class == BASE && m.flags & 8 == 0 && m.name != "<init>")
        .collect();
    leb(&mut b, fields.len());
    leb(&mut b, 0);
    leb(&mut b, direct.len());
    leb(&mut b, virtuals.len());
    for (i, (_, _, flags)) in fields.iter().enumerate() {
        leb(&mut b, if i == 0 { 0 } else { 1 });
        leb(&mut b, *flags);
    }
    for group in [direct, virtuals] {
        let mut previous = 0;
        for (i, m) in group {
            leb(&mut b, i - previous);
            leb(&mut b, m.flags as usize);
            leb(&mut b, offsets[i]);
            previous = i;
        }
    }
    patch(&mut b, class_off, ti(BASE));
    patch(&mut b, class_off + 4, 1);
    patch(&mut b, class_off + 8, ti(OBJECT));
    patch(&mut b, class_off + 16, 0xffffffff);
    patch(&mut b, class_off + 24, class_data_off);
    align(&mut b);
    let map_off = b.len();
    let mut map = vec![
        (0x0000, 1, 0),
        (0x0001, strings.len(), string_off),
        (0x0002, types.len(), type_off),
        (0x0003, protos.len(), proto_off),
        (0x0004, fields.len(), field_off),
        (0x0005, methods.len(), method_off),
        (0x0006, 1, class_off),
        (0x2002, strings.len(), string_data_off),
        (0x1001, lists, type_list_off),
        (0x2001, codes, code_off),
        (0x2000, 1, class_data_off),
        (0x1000, 1, map_off),
    ];
    map.sort_by_key(|x| x.2);
    u32out(&mut b, map.len());
    for (typ, count, offset) in map {
        u16out(&mut b, typ);
        u16out(&mut b, 0);
        u32out(&mut b, count);
        u32out(&mut b, offset);
    }
    let size = b.len();
    for (at, v) in [
        (32, size),
        (36, 0x70),
        (40, 0x12345678),
        (52, map_off),
        (56, strings.len()),
        (60, string_off),
        (64, types.len()),
        (68, type_off),
        (72, protos.len()),
        (76, proto_off),
        (80, fields.len()),
        (84, field_off),
        (88, methods.len()),
        (92, method_off),
        (96, 1),
        (100, class_off),
        (104, size - data_off),
        (108, data_off),
    ] {
        patch(&mut b, at, v);
    }
    let sha = Sha1::digest(&b[32..]);
    b[12..32].copy_from_slice(&sha);
    let (mut a, mut c) = (1u32, 0u32);
    for x in &b[12..] {
        a = (a + *x as u32) % 65521;
        c = (c + a) % 65521;
    }
    patch(&mut b, 8, ((c << 16) | a) as usize);
    assert!(b.len() < 16 * 1024);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_deterministic_dex_header_and_checksums() {
        let b = generate();
        assert_eq!(b, generate());
        assert_eq!(&b[..8], b"dex\n035\0");
        let read = |at| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(read(32), b.len());
        assert_eq!(read(36), 112);
        assert_eq!(read(96), 1);
        assert_eq!(&b[12..32], Sha1::digest(&b[32..]).as_slice());
        assert!(read(52) % 4 == 0 && read(52) < b.len());
        assert!(b.windows(BASE.len()).any(|w| w == BASE.as_bytes()));
        assert!(!b.windows(24).any(|w| w == b"com/github/tvbox/osc/base"));
        let digest = md5::Md5::digest(&b);
        assert_eq!(digest.len(), 16);
        if let Some(directory) = std::env::var_os("TVBOX_JAR_TEST_DIR") {
            // Optional input for a static SDK dexdump/checksum check, never APK/ART.
            let path = std::path::PathBuf::from(directory).join("minimal-spider.dex");
            std::fs::write(path, &b).unwrap();
        }
    }
}
