// SPDX-License-Identifier: MPL-2.0

//! Read one existing dummynet pipe at startup. FreeBSD exports its base
//! scheduler and internal FIFO in separate, non-atomic DN_CMD_GET replies.

use std::collections::HashSet;
use std::io;

const DN_MAX_ID: u32 = 65536;
const DN_LINK: u8 = 1;
const DN_FS: u8 = 2;
const DN_SCH: u8 = 3;
const DN_PROFILE: u8 = 7;
const DN_FLOW: u8 = 8;
const DN_TEXT: u8 = 9;
const DN_CMD_GET: u8 = 0x82;
const DN_SCHED_FIFO: u8 = 1;
const DN_HAVE_MASK: u32 = 1;
const REPLY_SIZE: usize = 4096;

// FreeBSD 15 amd64, netinet/ip_dummynet.h. copy_profile omits the samples.
const FS_SIZE: usize = 136;
const FS_NUMBER: usize = 8;
const FS_PARENT: usize = 84;
const LINK_NUMBER: usize = 8;
const LINK_BANDWIDTH: usize = 12;
const PROFILE_LINK: usize = 40;
const PROFILE_COUNT: usize = 52;
const SCHED_NUMBER: usize = 8;
const SCHED_FLAGS: usize = 16;
const SCHED_NAME: std::ops::Range<usize> = 20..36;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Pipe {
    pub(super) scheduler: &'static str,
    pub(super) bandwidth: u32,
    profile: Option<[u8; 48]>,
    internal: [u8; FS_SIZE],
    children: HashSet<u32>,
}

#[cfg(target_os = "freebsd")]
pub(super) fn inspect(pipe: std::num::NonZeroU16) -> io::Result<Pipe> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // FreeBSD netinet/in.h and netinet/ip_dummynet.h.
    const IP_DUMMYNET3: libc::c_int = 49;
    const DN_API_VERSION: u32 = 12500000;

    if !cfg!(target_arch = "x86_64")
        || !rustix::system::uname()
            .release()
            .to_bytes()
            .starts_with(b"15.")
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "dummynet inspection requires FreeBSD 15 amd64",
        ));
    }
    // SAFETY: geteuid takes no arguments.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }

    // SAFETY: socket takes only integer arguments and returns a fresh descriptor.
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::IPPROTO_RAW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is valid and ownership transfers exactly once.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut buf = [0u8; REPLY_SIZE];
    read_pair(u32::from(pipe.get()), |kind, number| {
        // dn_id followed by a single inclusive range.
        buf[..2].copy_from_slice(&16u16.to_ne_bytes());
        buf[2] = DN_CMD_GET;
        buf[3] = kind;
        buf[4..8].copy_from_slice(&DN_API_VERSION.to_ne_bytes());
        buf[8..12].copy_from_slice(&number.to_ne_bytes());
        buf[12..16].copy_from_slice(&number.to_ne_bytes());
        let mut len = buf.len() as libc::socklen_t;
        // SAFETY: buf is writable for len bytes and the socket stays open.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                IP_DUMMYNET3,
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        let reply = buf
            .get(..len as usize)
            .ok_or_else(|| invalid("oversized reply"))?;
        parse(reply, kind, number, buf.len())
    })
}

fn read_pair(number: u32, mut query: impl FnMut(u8, u32) -> io::Result<Pipe>) -> io::Result<Pipe> {
    let base = query(DN_SCH, number)?;
    let fifo = query(DN_LINK, number + DN_MAX_ID)?;
    if base.bandwidth != fifo.bandwidth {
        return Err(invalid("base and FIFO bandwidths disagree"));
    }
    if base.profile != fifo.profile {
        return Err(invalid("base and FIFO profile headers disagree"));
    }
    if !base.children.is_disjoint(&fifo.children) {
        return Err(invalid("public flowset claimed by both base and FIFO"));
    }

    // config_sched reuses a flowset at the scheduler number before allocating
    // one at number + DN_MAX_ID. The FIFO can therefore reuse the base's
    // internal flowset. Its queue count (oid.id) can change between reads.
    let fifo_number = number + DN_MAX_ID;
    let base_id = word(&base.internal, FS_NUMBER);
    let reused_child = base_id == number && base.children.contains(&number);
    if word(&base.internal, FS_PARENT) != number || !(base_id == fifo_number || reused_child) {
        return Err(invalid("unexpected base flowset"));
    }
    let shared = base_id == fifo_number && base.internal[8..] == fifo.internal[8..];
    let separate = word(&fifo.internal, FS_NUMBER) == fifo_number + DN_MAX_ID
        && word(&fifo.internal, FS_PARENT) == fifo_number;
    if !shared && !separate {
        return Err(invalid("unexpected FIFO flowset"));
    }
    Ok(base)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// Each object starts with an eight-byte dn_id. Decode native-endian fields
// from slices because records can start at unaligned addresses.
fn take<'a>(input: &mut &'a [u8], kind: u8, size: usize) -> io::Result<&'a [u8]> {
    let Some(&[lo, hi, ty, ..]) = input.get(..8) else {
        return Err(invalid("missing dummynet record"));
    };
    let len = usize::from(u16::from_ne_bytes([lo, hi]));
    if ty != kind || len < 8 || len > input.len() || (kind != DN_TEXT && len != size) {
        return Err(invalid("unexpected dummynet record type or size"));
    }
    let (record, rest) = input.split_at(len);
    *input = rest;
    Ok(record)
}

// Only read fixed offsets after take has checked the record size.
fn word(record: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(record[offset..offset + 4].try_into().unwrap())
}

fn flowsets(children: &[u8]) -> io::Result<HashSet<u32>> {
    // copy_fsk_list sets only len and type in the header and lists public IDs.
    let (children, remainder) = children[8..].as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(invalid("invalid dummynet child list"));
    }
    let mut ids = HashSet::new();
    for &child in children {
        let id = u32::from_ne_bytes(child);
        if !(1..DN_MAX_ID).contains(&id) || !ids.insert(id) {
            return Err(invalid("invalid dummynet child ID"));
        }
    }
    Ok(ids)
}

fn parse(mut reply: &[u8], kind: u8, number: u32, capacity: usize) -> io::Result<Pipe> {
    // Like dnctl, reserve room for one more fixed-size object. A range
    // reply can end on a record boundary when the kernel runs out of space.
    if reply.len() > capacity.saturating_sub(FS_SIZE) {
        return Err(invalid("possibly truncated dummynet reply"));
    }
    let cmd = take(&mut reply, DN_CMD_GET, 8)?;
    // For a range query cmd.id echoes the supplied buffer capacity.
    if cmd[3] != kind || word(cmd, 4) as usize != capacity {
        return Err(invalid("unexpected dummynet command reply"));
    }
    if reply.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "missing dummynet link",
        ));
    }
    let link = take(&mut reply, DN_LINK, 32)?;
    // config_profile copies the base ID to both links. copy_profile
    // exports only the header, so matching headers cannot verify samples.
    let profile = if reply.get(2) == Some(&DN_PROFILE) {
        let header = take(&mut reply, DN_PROFILE, 56)?;
        if word(header, PROFILE_LINK) != number % DN_MAX_ID
            || !(1..=1024).contains(&word(header, PROFILE_COUNT))
        {
            return Err(invalid("invalid dummynet profile"));
        }
        Some(header[8..].try_into().unwrap())
    } else {
        None
    };
    let fs = take(&mut reply, DN_FS, FS_SIZE)?;
    let sched = take(&mut reply, DN_SCH, 92)?;
    if word(link, LINK_NUMBER) != number || word(sched, SCHED_NUMBER) != number {
        return Err(invalid("unexpected dummynet link or scheduler"));
    }
    let name = std::ffi::CStr::from_bytes_until_nul(&sched[SCHED_NAME])
        .map_err(|_| invalid("invalid dummynet scheduler name"))?
        .to_bytes();
    let scheduler = match (kind, sched[3], name) {
        (DN_LINK, DN_SCHED_FIFO, b"FIFO") => "FIFO",
        (DN_SCH, 6, b"FQ_CODEL") => "FQ_CODEL",
        (DN_SCH, 8, b"CAKE") => "CAKE",
        _ => return Err(invalid("unsupported dummynet scheduler or subtype")),
    };
    let children = flowsets(take(&mut reply, DN_TEXT, 0)?)?;
    // sch.oid.id counts instances. copy_si_cb replaces each flow ID with a hash.
    let instances = word(sched, 4);
    if word(sched, SCHED_FLAGS) & DN_HAVE_MASK == 0 && instances > 1 {
        return Err(invalid("multiple unmasked dummynet instances"));
    }
    for _ in 0..instances {
        take(&mut reply, DN_FLOW, 96)?;
    }
    if !reply.is_empty() {
        return Err(invalid("unexpected trailing dummynet records"));
    }
    Ok(Pipe {
        scheduler,
        bandwidth: word(link, LINK_BANDWIDTH),
        profile,
        internal: fs.try_into().unwrap(),
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(base: &[u8], fifo: &[u8]) -> io::Result<Pipe> {
        read_pair(42, |kind, number| {
            let bytes = match (kind, number) {
                (3, 42) => base,
                (1, 65578) => fifo,
                _ => panic!("unexpected dummynet query"),
            };
            parse(bytes, kind, number, REPLY_SIZE)
        })
    }

    #[test]
    fn only_accept_a_complete_reply_for_the_requested_pipe() {
        // FreeBSD 15.1 FQ-CoDel layout with renumbered IDs, an active
        // instance, public child 17 and the shared, idle FIFO flowset.
        let mut base = vec![0u8; 376];
        for (offset, size, kind) in [
            (0, 8u16, 130),
            (8, 32, 1),
            (40, 136, 2),
            (176, 92, 3),
            (268, 12, 9),
            (280, 96, 8),
        ] {
            base[offset..offset + 2].copy_from_slice(&size.to_ne_bytes());
            base[offset + 2] = kind;
        }
        base[3] = 3;
        base[4..8].copy_from_slice(&4096u32.to_ne_bytes());
        base[16..20].copy_from_slice(&42u32.to_ne_bytes());
        base[20..24].copy_from_slice(&50000123u32.to_ne_bytes());
        base[48..52].copy_from_slice(&65578u32.to_ne_bytes());
        base[124..128].copy_from_slice(&42u32.to_ne_bytes());
        base[179] = 6;
        base[180..184].copy_from_slice(&1u32.to_ne_bytes());
        base[184..188].copy_from_slice(&42u32.to_ne_bytes());
        base[196..204].copy_from_slice(b"FQ_CODEL");
        base[272..276].fill(0xff); // unused DN_TEXT.id
        base[276..280].copy_from_slice(&17u32.to_ne_bytes());
        base[284..288].copy_from_slice(&1234u32.to_ne_bytes()); // flow hash

        let mut fifo = base[..276].to_vec();
        fifo[3] = 1;
        fifo[16..20].copy_from_slice(&65578u32.to_ne_bytes());
        fifo[179] = 1;
        fifo[180..184].fill(0);
        fifo[184..188].copy_from_slice(&65578u32.to_ne_bytes());
        fifo[196..204].copy_from_slice(b"FIFO\0\0\0\0");
        fifo[268..270].copy_from_slice(&8u16.to_ne_bytes());

        let pipe = pair(&base, &fifo).unwrap();
        assert_eq!(pipe.scheduler, "FQ_CODEL");
        assert_eq!(pipe.bandwidth, 50000123);
        for len in 0..base.len() {
            assert!(pair(&base[..len], &fifo).is_err());
        }
        for len in 0..fifo.len() {
            assert!(pair(&base, &fifo[..len]).is_err());
        }

        // Change one field at a time, keeping a well-framed flowset and scheduler.
        for (offset, field) in [
            (3, "command subtype"),
            (4, "command capacity"),
            (16, "link ID"),
            (20, "bandwidth"),
            (48, "flowset ID"),
            (56, "shared flowset queue size"),
            (124, "flowset parent"),
            (179, "scheduler type"),
            (184, "scheduler ID"),
            (196, "scheduler name"),
        ] {
            let mut wrong = fifo.clone();
            wrong[offset] += 1;
            assert!(pair(&base, &wrong).is_err(), "FIFO {field}");
        }
        let mut missing = fifo.clone();
        missing.drain(40..176);
        assert!(pair(&base, &missing).is_err());

        let mut changed = base.clone();
        changed[179] = 8;
        assert!(pair(&changed, &fifo).is_err(), "base scheduler subtype");
        changed[196..204].copy_from_slice(b"CAKE\0\0\0\0");
        assert_eq!(pair(&changed, &fifo).unwrap().scheduler, "CAKE");
        changed[179] = 7;
        changed[196..204].copy_from_slice(b"FQ_PIE\0\0");
        assert!(pair(&changed, &fifo).is_err(), "unqualified scheduler");

        let mut separate = fifo.clone();
        separate[48..52].copy_from_slice(&131114u32.to_ne_bytes());
        assert!(pair(&base, &separate).is_err());
        separate[124..128].copy_from_slice(&65578u32.to_ne_bytes());
        assert!(pair(&base, &separate).is_ok());
        let mut reused = base.clone();
        reused[48..52].copy_from_slice(&42u32.to_ne_bytes());
        assert!(pair(&reused, &separate).is_err());
        reused[276..280].copy_from_slice(&42u32.to_ne_bytes());
        assert!(pair(&reused, &separate).is_ok());
        assert!(pair(&reused, &fifo).is_err());
        separate[268..270].copy_from_slice(&12u16.to_ne_bytes());
        separate.extend_from_slice(&17u32.to_ne_bytes());
        assert!(pair(&base, &separate).is_err(), "conflicting child owners");

        let mut masked = base.clone();
        masked.extend_from_slice(&base[280..]);
        masked[180..184].copy_from_slice(&2u32.to_ne_bytes());
        assert!(pair(&masked, &fifo).is_err());
        masked[192..196].copy_from_slice(&1u32.to_ne_bytes());
        assert!(pair(&masked, &fifo).is_ok());
        let mut full = masked.clone();
        full[180..184].copy_from_slice(&39u32.to_ne_bytes());
        full.extend(base[280..].repeat(37));
        assert!(pair(&full, &fifo).is_err(), "possibly truncated GET");
        masked[276..280].copy_from_slice(&65536u32.to_ne_bytes());
        assert!(pair(&masked, &fifo).is_err());

        // Both 56-byte summaries name the base link, including the FIFO copy.
        let mut profile = [0u8; 56];
        profile[..2].copy_from_slice(&56u16.to_ne_bytes());
        profile[2] = 7;
        profile[40..44].copy_from_slice(&42u32.to_ne_bytes());
        profile[52..56].copy_from_slice(&1024u32.to_ne_bytes());
        base.splice(40..40, profile);
        assert!(pair(&base, &fifo).is_err());
        fifo.splice(40..40, profile);
        assert_eq!(pair(&base, &fifo).unwrap().bandwidth, 50000123);
        fifo[48] = b'x';
        assert!(pair(&base, &fifo).is_err(), "profile name");
        fifo[48] = 0;
        for count in [0u32, 1025] {
            for reply in [&mut base, &mut fifo] {
                reply[92..96].copy_from_slice(&count.to_ne_bytes());
            }
            assert!(pair(&base, &fifo).is_err(), "profile count {count}");
        }
        for reply in [&mut base, &mut fifo] {
            reply[92..96].copy_from_slice(&1024u32.to_ne_bytes());
            reply[80..84].copy_from_slice(&43u32.to_ne_bytes());
        }
        assert!(pair(&base, &fifo).is_err());
    }
}
