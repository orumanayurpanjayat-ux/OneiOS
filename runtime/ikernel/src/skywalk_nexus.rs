// SPDX-License-Identifier: GPL-3.0-or-later

//! Skywalk Nexus Controller (`__nexus_open`..`__nexus_set_opt`, Darwin syscalls `503..509`) and
//! `NEXUS_TYPE_USER_PIPE` channel backend for `ikernel`.
//!
//! ABI structs, constants, and semantics match XNU 12377 (`bsd/skywalk/nexus/os_nexus_private.h`,
//! `os_nexus.h`, `nexus_syscalls.c`, `nexus.c`, `upipe/nx_user_pipe.c`) and iOS 27.2.1 (`24B156`)
//! `libsystem_kernel.dylib`.
//!
//! Shares the exact Skywalk channel memory layout and `SK_MD_REDZONE_COOKIE` with `bt.rs` so
//! processes such as `bluetoothd` can use both `com.apple.uart.sk.bluetooth` kernel-pipe channels
//! and user-pipe nexus channels concurrently without redzone cookie mismatch.

use core::ffi::c_int;
use core::mem::{offset_of, size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::collections::{BTreeMap, VecDeque};

use super::{
    align64, map_skywalk_region, monotonic_ns, move_fd_high, unmap_skywalk_region, valid_guest_range, ChEvThresh,
    ChInfo, ChInit, MetadataPreamble, NxprovParams, RingOfs, UserBuflet, UserChannelRing, UserChannelSchemaHdr,
    UserPacket, UserSlotDesc, CHANNEL_RING_ID_ANY, CHANNEL_SYNCF_ALLOC, CHANNEL_SYNCF_ALLOC_BUF, CHANNEL_SYNCF_FREE,
    CHANNEL_SYNCF_LARGE_ALLOC, CHANNEL_SYNCF_PURGE, CHANNEL_SYNC_RX, CHANNEL_SYNC_TX, CHANNEL_SYNC_UPP,
    CHMODE_EVENT_RING, CHMODE_LOW_LATENCY, CHMODE_USER_PACKET_POOL, CHOPT_IF_ADV_CONF, CHOPT_RX_LOWAT_THRESH,
    CHOPT_TX_LOWAT_THRESH, CR_KIND_ALLOC, CR_KIND_FREE, CR_KIND_RX, CR_KIND_TX, CSM_ACTIVE, CSM_CURRENT_VERSION,
    NEXUS_META_SUBTYPE_RAW, NEXUS_META_TYPE_PACKET, OBJ_IDX_NONE, QUM_F_FINALIZED, SD_IDX_VALID, SK_MD_OBJ_SIZE,
    SK_MD_REDZONE_COOKIE,
};
use crate::darwin as d;
use crate::global::Global;
use crate::lock::{Hold, Lock};
use crate::sys::errno;
use crate::trap::Sys;

// ---- XNU 12377 Skywalk Nexus ABI constants --------------------------------------------------------------------------

pub const NEXUSCTL_INIT_VERSION_1: u32 = 1;
pub const NEXUSCTL_INIT_CURRENT_VERSION: u32 = NEXUSCTL_INIT_VERSION_1;

pub const NXPROV_REG_VERSION_1: u32 = 1;
pub const NXPROV_REG_CURRENT_VERSION: u32 = NXPROV_REG_VERSION_1;

pub const NEXUS_TYPE_USER_PIPE: u32 = 0;
pub const NEXUS_TYPE_KERNEL_PIPE: u32 = 1;
pub const NEXUS_TYPE_NET_IF: u32 = 2;
pub const NEXUS_TYPE_FLOW_SWITCH: u32 = 3;

pub const NEXUS_PORT_USER_PIPE_CLIENT: u16 = 0;
pub const NEXUS_PORT_USER_PIPE_SERVER: u16 = 1;
pub const NEXUS_PORT_ANY: u16 = u16::MAX;
pub const NEXUS_MAX_KEY_LEN: u32 = 1024;

pub const OS_NEXUS_SHARED_USER_CONTROLLER_FD: c_int = -1;

// `nxp_flags` bits.
pub const NXPF_ANONYMOUS: u32 = 0x1;
pub const NXPF_USER_CHANNEL: u32 = 0x2;
pub const NXPF_NETIF_LLINK: u32 = 0x4;
pub const NXPF_MASK: u32 = NXPF_ANONYMOUS | NXPF_USER_CHANNEL | NXPF_NETIF_LLINK;

// `nxp_capabilities` bits.
pub const NXPCAP_CHECKSUM_PARTIAL: u32 = 0x1;
pub const NXPCAP_USER_PACKET_POOL: u32 = 0x2;
pub const NXPCAP_USER_CHANNEL: u32 = 0x4;

// `nxpreg_requested` bits.
pub const NXPREQ_TX_RINGS: u32 = 1 << 0;
pub const NXPREQ_RX_RINGS: u32 = 1 << 1;
pub const NXPREQ_TX_SLOTS: u32 = 1 << 2;
pub const NXPREQ_RX_SLOTS: u32 = 1 << 3;
pub const NXPREQ_BUF_SIZE: u32 = 1 << 4;
pub const NXPREQ_META_SIZE: u32 = 1 << 5;
pub const NXPREQ_STATS_SIZE: u32 = 1 << 6;
pub const NXPREQ_ANONYMOUS: u32 = 1 << 7;
pub const NXPREQ_PIPES: u32 = 1 << 8;
pub const NXPREQ_EXTENSIONS: u32 = 1 << 9;
pub const NXPREQ_MHINTS: u32 = 1 << 10;
pub const NXPREQ_FLOWADV_MAX: u32 = 1 << 11;
pub const NXPREQ_QMAP: u32 = 1 << 12;
pub const NXPREQ_CHECKSUM_OFFLOAD: u32 = 1 << 13;
pub const NXPREQ_USER_PACKET_POOL: u32 = 1 << 14;
pub const NXPREQ_CAPABILITIES: u32 = 1 << 15;
pub const NXPREQ_NEXUSADV_SIZE: u32 = 1 << 16;
pub const NXPREQ_IFINDEX: u32 = 1 << 17;
pub const NXPREQ_USER_CHANNEL: u32 = 1 << 18;
pub const NXPREQ_MAX_FRAGS: u32 = 1 << 19;
pub const NXPREQ_REJECT_ON_CLOSE: u32 = 1 << 20;
pub const NXPREQ_LARGE_BUF_SIZE: u32 = 1 << 21;

// Nexus options (`__nexus_get_opt` / `__nexus_set_opt`).
pub const NXOPT_NEXUS_PROV_LIST: u32 = 1;
pub const NXOPT_NEXUS_PROV_ENTRY: u32 = 2;
pub const NXOPT_NEXUS_LIST: u32 = 20;
pub const NXOPT_NEXUS_BIND: u32 = 21;
pub const NXOPT_NEXUS_UNBIND: u32 = 22;
pub const NXOPT_CHANNEL_LIST: u32 = 30;
pub const NXOPT_NEXUS_CONFIG: u32 = 40;

// `nb_flags` bits for `NXOPT_NEXUS_BIND`.
pub const NBR_MATCH_PID: u32 = 0x1;
pub const NBR_MATCH_EXEC_UUID: u32 = 0x2;
pub const NBR_MATCH_KEY: u32 = 0x4;
pub const NBR_MATCH_MASK: u32 = NBR_MATCH_PID | NBR_MATCH_EXEC_UUID | NBR_MATCH_KEY;

// `nc_cmd` values for `NXOPT_NEXUS_CONFIG`.
pub const NXCFG_CMD_ATTACH: u32 = 0;
pub const NXCFG_CMD_DETACH: u32 = 1;
pub const NXCFG_CMD_FLOW_ADD: u32 = 20;
pub const NXCFG_CMD_FLOW_DEL: u32 = 21;
pub const NXCFG_CMD_FLOW_CONFIG: u32 = 22;
pub const NXCFG_CMD_NETEM: u32 = 30;
pub const NXCFG_CMD_GET_LLINK_INFO: u32 = 40;

// Limits matching XNU `nexus.c` / `nx_user_pipe.c`.
const MAX_NUM_REG_ENTRIES: usize = 256;
const MAX_NUM_NX_UUIDS: usize = 4096;
const MAX_NUM_CH_UUIDS: usize = 4096;

const NX_UPIPE_RINGSIZE: u32 = 128;
const NX_UPIPE_MINSLOTS: u32 = 2;
const NX_UPIPE_MAXSLOTS: u32 = 4096;
const NX_UPIPE_BUFSIZE: u32 = 2048;
const NX_UPIPE_MINBUFSIZE: u32 = 64;
const NX_UPIPE_MAXBUFSIZE: u32 = 65536;
const NX_UPIPE_MAXRINGS: u32 = 16;
const NX_UPIPE_MAXPIPES: u32 = 64;

const UPIPE_RX_QUEUE_MAX: usize = 1024;
const UPIPE_PENDING_MAX: usize = 64;

// ---- XNU 12377 Skywalk Nexus ABI structs ----------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NxctlInit {
    pub ni_version: u32,
    pub __ni_align: u32,
    pub ni_guard: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NxprovReg {
    pub nxpreg_version: u32,
    pub nxpreg_requested: u32,
    pub nxpreg_params: NxprovParams,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NxprovRegEnt {
    pub npre_prov_uuid: [u8; 16],
    pub npre_prov_params: NxprovParams,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NxprovListReq {
    pub nrl_num_regs: u32,
    pub __nrl_align: u32,
    pub nrl_regs: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NxListReq {
    pub nl_prov_uuid: [u8; 16],
    pub nl_num_nx_uuids: u32,
    pub __nl_align: u32,
    pub nl_nx_uuids: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NxBindReq {
    pub nb_nx_uuid: [u8; 16],
    pub nb_port: u16,
    pub nb_flags: u32,
    pub nb_exec_uuid: [u8; 16],
    pub nb_key: u64,
    pub nb_key_len: u32,
    pub nb_pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NxUnbindReq {
    pub nu_nx_uuid: [u8; 16],
    pub nu_port: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ChListReq {
    pub cl_nx_uuid: [u8; 16],
    pub cl_num_ch_uuids: u32,
    pub __cl_align: u32,
    pub cl_ch_uuids: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NxCfgReq {
    pub nc_nx_uuid: [u8; 16],
    pub nc_cmd: u32,
    pub nc_req_len: u32,
    pub nc_req: u64,
}

#[repr(C, align(8))]
#[derive(Clone, Copy, Debug)]
pub struct NxSpecReq {
    pub nsr_name: [u8; 64],
    pub nsr_flags: u32,
    pub nsr_if_uuid: [u8; 16],
}

// Compile-time ABI layout verification against XNU 12377 (`os_nexus_private.h`).
const _: () = {
    assert!(d::B___nexus_open == crate::gen::B___nexus_open);
    assert!(d::B___nexus_register == crate::gen::B___nexus_register);
    assert!(d::B___nexus_deregister == crate::gen::B___nexus_deregister);
    assert!(d::B___nexus_create == crate::gen::B___nexus_create);
    assert!(d::B___nexus_destroy == crate::gen::B___nexus_destroy);
    assert!(d::B___nexus_get_opt == crate::gen::B___nexus_get_opt);
    assert!(d::B___nexus_set_opt == crate::gen::B___nexus_set_opt);

    assert!(size_of::<NxctlInit>() == 16);
    assert!(offset_of!(NxctlInit, ni_version) == 0);
    assert!(offset_of!(NxctlInit, ni_guard) == 8);

    assert!(size_of::<NxprovReg>() == 256);
    assert!(offset_of!(NxprovReg, nxpreg_version) == 0);
    assert!(offset_of!(NxprovReg, nxpreg_requested) == 4);
    assert!(offset_of!(NxprovReg, nxpreg_params) == 64);

    assert!(size_of::<NxprovRegEnt>() == 256);
    assert!(offset_of!(NxprovRegEnt, npre_prov_uuid) == 0);
    assert!(offset_of!(NxprovRegEnt, npre_prov_params) == 64);

    assert!(size_of::<NxprovListReq>() == 16);
    assert!(offset_of!(NxprovListReq, nrl_num_regs) == 0);
    assert!(offset_of!(NxprovListReq, nrl_regs) == 8);

    assert!(size_of::<NxListReq>() == 32);
    assert!(offset_of!(NxListReq, nl_prov_uuid) == 0);
    assert!(offset_of!(NxListReq, nl_num_nx_uuids) == 16);
    assert!(offset_of!(NxListReq, nl_nx_uuids) == 24);

    assert!(size_of::<NxBindReq>() == 56);
    assert!(offset_of!(NxBindReq, nb_nx_uuid) == 0);
    assert!(offset_of!(NxBindReq, nb_port) == 16);
    assert!(offset_of!(NxBindReq, nb_flags) == 20);
    assert!(offset_of!(NxBindReq, nb_exec_uuid) == 24);
    assert!(offset_of!(NxBindReq, nb_key) == 40);
    assert!(offset_of!(NxBindReq, nb_key_len) == 48);
    assert!(offset_of!(NxBindReq, nb_pid) == 52);

    assert!(size_of::<NxUnbindReq>() == 18);
    assert!(offset_of!(NxUnbindReq, nu_nx_uuid) == 0);
    assert!(offset_of!(NxUnbindReq, nu_port) == 16);

    assert!(size_of::<ChListReq>() == 32);
    assert!(offset_of!(ChListReq, cl_nx_uuid) == 0);
    assert!(offset_of!(ChListReq, cl_num_ch_uuids) == 16);
    assert!(offset_of!(ChListReq, cl_ch_uuids) == 24);

    assert!(size_of::<NxCfgReq>() == 32);
    assert!(offset_of!(NxCfgReq, nc_nx_uuid) == 0);
    assert!(offset_of!(NxCfgReq, nc_cmd) == 16);
    assert!(offset_of!(NxCfgReq, nc_req_len) == 20);
    assert!(offset_of!(NxCfgReq, nc_req) == 24);

    assert!(size_of::<NxSpecReq>() == 88);
    assert!(offset_of!(NxSpecReq, nsr_flags) == 64);
    assert!(offset_of!(NxSpecReq, nsr_if_uuid) == 68);
};

// ---- Internal data structures ---------------------------------------------------------------------------------------

struct NexusController {
    fd: c_int,
    guard: u64,
    uuid: [u8; 16],
}

struct NexusProvider {
    uuid: [u8; 16],
    ctl_fd: c_int,
    params: NxprovParams,
}

#[derive(Clone)]
struct NexusPortBind {
    flags: u32,
    pid: i32,
    exec_uuid: [u8; 16],
    key: Vec<u8>,
}

#[derive(Clone)]
struct UpipePacket {
    ring_idx: usize,
    data: Vec<u8>,
    flow_id: [u8; 16],
    svc_class: u32,
    headroom: u8,
    l2_len: u8,
    link_flags: u16,
    pflags: u64,
}

struct NexusInstance {
    uuid: [u8; 16],
    prov_uuid: [u8; 16],
    ctl_fd: c_int,
    params: NxprovParams,
    bindings: BTreeMap<u16, NexusPortBind>,
    /// Packets sent to a port whose peer channel has not opened yet (bounded to `UPIPE_PENDING_MAX`).
    pending: BTreeMap<u16, VecDeque<UpipePacket>>,
}

impl NexusInstance {
    fn max_ports(&self) -> u16 {
        match self.params.nxp_type {
            NEXUS_TYPE_USER_PIPE => 2,
            _ => 64,
        }
    }

    fn is_anonymous(&self) -> bool {
        (self.params.nxp_flags & NXPF_ANONYMOUS) != 0
    }
}

#[derive(Clone, Copy)]
struct RingLayout {
    ring_off: u64,
    sd_off: u64,
    ring_id: u16,
}

struct UpipeChannel {
    chan_fd: c_int,
    wake_wr: c_int,
    guard: u64,
    ch_uuid: [u8; 16],
    nx_uuid: [u8; 16],
    port: u16,
    upp: bool,
    defunct: bool,
    buf_size: u32,
    tx_slots: u32,
    rx_slots: u32,
    af_slots: u32,
    num_pkts: u32,
    mem_base: u64,
    mem_map_size: u64,
    tx_rings: Vec<RingLayout>,
    rx_rings: Vec<RingLayout>,
    alloc_ring_off: u64,
    free_ring_off: u64,
    alloc_sd_off: u64,
    free_sd_off: u64,
    md_region_off: u64,
    buf_region_off: u64,
    free_pool: VecDeque<u32>,
    rx_queue: VecDeque<UpipePacket>,
    cinfo: ChInfo,
}

impl UpipeChannel {
    #[inline]
    unsafe fn schema_ptr(&self) -> *mut UserChannelSchemaHdr {
        self.mem_base as usize as *mut UserChannelSchemaHdr
    }

    #[inline]
    unsafe fn ring_ptr(&self, off: u64) -> *mut UserChannelRing {
        (self.mem_base + off) as usize as *mut UserChannelRing
    }

    #[inline]
    unsafe fn sd_ptr(&self, sd_off: u64, idx: u32) -> *mut UserSlotDesc {
        ((self.mem_base + sd_off) as usize as *mut UserSlotDesc).add(idx as usize)
    }

    #[inline]
    unsafe fn preamble_ptr(&self, midx: u32) -> *mut MetadataPreamble {
        (self.mem_base + self.md_region_off + u64::from(midx) * u64::from(SK_MD_OBJ_SIZE)) as usize
            as *mut MetadataPreamble
    }

    #[inline]
    unsafe fn packet_ptr(&self, midx: u32) -> *mut UserPacket {
        (self.mem_base
            + self.md_region_off
            + u64::from(midx) * u64::from(SK_MD_OBJ_SIZE)
            + size_of::<MetadataPreamble>() as u64) as usize as *mut UserPacket
    }

    #[inline]
    unsafe fn buf_ptr(&self, bidx: u32) -> *mut u8 {
        (self.mem_base + self.buf_region_off + u64::from(bidx) * u64::from(self.buf_size)) as usize as *mut u8
    }

    #[inline]
    fn buf_addr(&self, bidx: u32) -> u64 {
        self.mem_base + self.buf_region_off + u64::from(bidx) * u64::from(self.buf_size)
    }

    #[inline]
    fn non_upp_tx_midx(&self, ring_idx: usize, slot: u32) -> u32 {
        (ring_idx as u32) * self.tx_slots + slot
    }

    #[inline]
    fn non_upp_rx_midx(&self, ring_idx: usize, slot: u32) -> u32 {
        (self.tx_rings.len() as u32) * self.tx_slots + (ring_idx as u32) * self.rx_slots + slot
    }

    unsafe fn init_packet(&self, midx: u32) {
        let md_off = u64::from(midx) * u64::from(SK_MD_OBJ_SIZE) + size_of::<MetadataPreamble>() as u64;
        // SAFETY: midx < self.num_pkts and region is mapped RW.
        unsafe {
            ptr::write(
                self.preamble_ptr(midx),
                MetadataPreamble {
                    mdp_redzone: md_off ^ SK_MD_REDZONE_COOKIE,
                    mdp_idx: midx,
                    mdp_type: NEXUS_META_TYPE_PACKET as u16,
                    mdp_subtype: NEXUS_META_SUBTYPE_RAW as u16,
                },
            );
            let mut pkt: UserPacket = zeroed();
            pkt.pkt_qum.qum_buf = UserBuflet {
                nbft_addr: 0,
                baddr: self.buf_addr(midx),
                bft_idx: OBJ_IDX_NONE,
                bidx: midx,
                nbft_idx: OBJ_IDX_NONE,
                dlim: self.buf_size,
                doff: 0,
                dlen: 0,
                flag: 0,
            };
            pkt.pkt_bufs_max = 1;
            pkt.pkt_bufs_cnt = 1;
            ptr::write(self.packet_ptr(midx), pkt);
        }
    }

    unsafe fn reset_packet_for_user(&self, midx: u32) {
        // SAFETY: midx < self.num_pkts and region is mapped RW.
        unsafe {
            let pkt = &mut *self.packet_ptr(midx);
            pkt.pkt_qum.flow_id = [0; 16];
            pkt.pkt_qum.qum_len = 0;
            pkt.pkt_qum.qum_svc_class = 0;
            pkt.pkt_qum.qum_qflags = 0;
            pkt.pkt_qum.qum_usecnt = 0;
            pkt.pkt_qum.qum_buf.nbft_addr = 0;
            pkt.pkt_qum.qum_buf.baddr = self.buf_addr(midx);
            pkt.pkt_qum.qum_buf.bidx = midx;
            pkt.pkt_qum.qum_buf.nbft_idx = OBJ_IDX_NONE;
            pkt.pkt_qum.qum_buf.dlim = self.buf_size;
            pkt.pkt_qum.qum_buf.doff = 0;
            pkt.pkt_qum.qum_buf.dlen = 0;
            pkt.pkt_qum.qum_buf.flag = 0;
            pkt.pkt_link_flags = 0;
            pkt.pkt_headroom = 0;
            pkt.pkt_l2_len = 0;
            pkt.pkt_pflags = 0;
            pkt.pkt_bufs_max = 1;
            pkt.pkt_bufs_cnt = 1;
        }
    }

    fn signal_rx(&self) {
        if self.wake_wr >= 0 {
            let b = [1u8];
            // SAFETY: non-blocking write on open socketpair peer end.
            unsafe { libc::send(self.wake_wr, b.as_ptr().cast(), 1, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
        }
    }

    fn clear_rx(&self) {
        let mut sink = [0u8; 64];
        // SAFETY: non-blocking drain of notification bytes from chan_fd.
        loop {
            let n = unsafe { libc::recv(self.chan_fd, sink.as_mut_ptr().cast(), sink.len(), libc::MSG_DONTWAIT) };
            if n <= 0 {
                break;
            }
        }
    }

    fn close_wake_wr(&mut self) {
        if self.wake_wr >= 0 {
            let fd = self.wake_wr;
            self.wake_wr = -1;
            // SAFETY: closing peer end delivers EPOLLHUP / EV_EOF to any waiter on chan_fd.
            unsafe { libc::close(fd) };
        }
    }

    fn mark_defunct(&mut self) {
        if self.mem_base != 0 {
            // SAFETY: schema_ptr points to mapped shared memory; atomic clear of CSM_ACTIVE.
            unsafe {
                let flags_ptr = ptr::addr_of_mut!((*self.schema_ptr()).csm_flags) as *const AtomicU32;
                (*flags_ptr).fetch_and(!CSM_ACTIVE, Ordering::Release);
            }
        }
        self.defunct = true;
        self.close_wake_wr();
    }

    fn take_mapping(&mut self) -> (u64, u64) {
        let out = (self.mem_base, self.mem_map_size);
        self.mem_base = 0;
        self.mem_map_size = 0;
        out
    }

    fn push_rx(&mut self, pkt: UpipePacket) {
        if self.rx_queue.len() >= UPIPE_RX_QUEUE_MAX {
            self.rx_queue.pop_front();
        }
        self.rx_queue.push_back(pkt);
    }

    fn drain_tx(&mut self, out: &mut Vec<UpipePacket>) -> c_int {
        if self.defunct {
            return d::ENXIO_;
        }
        let nslots = self.tx_slots;
        let now = monotonic_ns();
        // SAFETY: rings and slot descriptors lie inside self.mem_base..self.mem_base+self.mem_map_size.
        unsafe {
            for (ridx, rl) in self.tx_rings.iter().copied().enumerate() {
                let ring = &mut *self.ring_ptr(rl.ring_off);
                let head = ptr::read_volatile(&ring.ring_head);
                let mut khead = ring.ring_khead;
                if head >= nslots || khead >= nslots {
                    return d::EFAULT_;
                }
                while khead != head {
                    let sd = &mut *self.sd_ptr(rl.sd_off, khead);
                    if (sd.sd_flags & SD_IDX_VALID) != 0 {
                        let midx = sd.sd_md_idx;
                        if midx >= self.num_pkts {
                            return d::EFAULT_;
                        }
                        let pkt = &*self.packet_ptr(midx);
                        let bidx = pkt.pkt_qum.qum_buf.bidx;
                        let doff = pkt.pkt_qum.qum_buf.doff as usize;
                        let bdlen = pkt.pkt_qum.qum_buf.dlen as usize;
                        let qlen = pkt.pkt_qum.qum_len as usize;
                        let dlen = if bdlen != 0 {
                            bdlen
                        } else if qlen != 0 {
                            qlen
                        } else {
                            sd.sd_len as usize
                        };
                        if bidx < self.num_pkts && dlen > 0 && doff.saturating_add(dlen) <= self.buf_size as usize {
                            let bytes = core::slice::from_raw_parts(self.buf_ptr(bidx).add(doff), dlen);
                            out.push(UpipePacket {
                                ring_idx: ridx,
                                data: bytes.to_vec(),
                                flow_id: pkt.pkt_qum.flow_id,
                                svc_class: pkt.pkt_qum.qum_svc_class,
                                headroom: pkt.pkt_headroom,
                                l2_len: pkt.pkt_l2_len,
                                link_flags: pkt.pkt_link_flags,
                                pflags: pkt.pkt_pflags,
                            });
                        }
                        if self.upp {
                            sd.sd_md_idx = OBJ_IDX_NONE;
                            sd.sd_flags &= !SD_IDX_VALID;
                            sd.sd_len = 0;
                            self.reset_packet_for_user(midx);
                            self.free_pool.push_back(midx);
                        } else {
                            let owned = self.non_upp_tx_midx(ridx, khead);
                            self.reset_packet_for_user(owned);
                            sd.sd_md_idx = owned;
                            sd.sd_flags = SD_IDX_VALID;
                            sd.sd_len = 0;
                        }
                    }
                    khead = (khead + 1) % nslots;
                }
                ring.ring_khead = khead;
                ptr::write_volatile(&mut ring.ring_tail, (khead + nslots - 1) % nslots);
                ring.ring_sync_time = now;
            }
            if self.upp {
                self.update_upp_stats();
            }
            core::sync::atomic::fence(Ordering::SeqCst);
        }
        0
    }

    fn publish_rx(&mut self, explicit_sync: bool) -> c_int {
        if self.defunct && !explicit_sync {
            return d::ENXIO_;
        }
        let nslots = self.rx_slots;
        let now = monotonic_ns();
        let mut delivered_any = false;
        let mut any_unread = false;
        // SAFETY: rings and slot descriptors lie inside self.mem_base..self.mem_base+self.mem_map_size.
        unsafe {
            // 1. Reclaim slots consumed by userspace on every RX ring.
            for (ridx, rl) in self.rx_rings.iter().copied().enumerate() {
                let ring = self.ring_ptr(rl.ring_off);
                let head = AtomicU32::from_ptr(&raw mut (*ring).ring_head).load(Ordering::Acquire);
                let mut khead = (*ring).ring_khead;
                let tail_ptr = AtomicU32::from_ptr(&raw mut (*ring).ring_tail);
                let tail = tail_ptr.load(Ordering::Relaxed);
                if head >= nslots || khead >= nslots || tail >= nslots {
                    return d::EFAULT_;
                }
                let distance = |idx| (idx + nslots - khead) % nslots;
                if distance(head) > distance(tail) {
                    return d::EFAULT_;
                }
                while khead != head {
                    let sd = &mut *self.sd_ptr(rl.sd_off, khead);
                    if self.upp {
                        if (sd.sd_flags & SD_IDX_VALID) != 0 {
                            let midx = sd.sd_md_idx;
                            sd.sd_md_idx = OBJ_IDX_NONE;
                            sd.sd_flags &= !SD_IDX_VALID;
                            sd.sd_len = 0;
                            if midx < self.num_pkts {
                                self.reset_packet_for_user(midx);
                                self.free_pool.push_back(midx);
                            }
                        }
                    } else {
                        let midx = self.non_upp_rx_midx(ridx, khead);
                        self.reset_packet_for_user(midx);
                        sd.sd_md_idx = midx;
                        sd.sd_flags = SD_IDX_VALID;
                        sd.sd_len = 0;
                    }
                    khead = (khead + 1) % nslots;
                }
                (*ring).ring_khead = khead;
            }

            // 2. Publish queued packets into target RX rings.
            let num_rx = self.rx_rings.len();
            let mut requeue: VecDeque<UpipePacket> = VecDeque::new();
            while let Some(upkt) = self.rx_queue.pop_front() {
                let ridx = if upkt.ring_idx < num_rx { upkt.ring_idx } else { 0 };
                let rl = self.rx_rings[ridx];
                let ring = self.ring_ptr(rl.ring_off);
                let khead = (*ring).ring_khead;
                let tail_ptr = AtomicU32::from_ptr(&raw mut (*ring).ring_tail);
                let tail = tail_ptr.load(Ordering::Relaxed);
                if (tail + 1) % nslots == khead {
                    requeue.push_back(upkt);
                    continue;
                }
                let midx = if self.upp {
                    let Some(m) = self.free_pool.pop_front() else {
                        requeue.push_back(upkt);
                        break;
                    };
                    m
                } else {
                    self.non_upp_rx_midx(ridx, tail)
                };

                let cap = self.buf_size as usize;
                let n = upkt.data.len().min(cap);
                ptr::copy_nonoverlapping(upkt.data.as_ptr(), self.buf_ptr(midx), n);
                self.reset_packet_for_user(midx);
                let pkt = &mut *self.packet_ptr(midx);
                pkt.pkt_qum.flow_id = upkt.flow_id;
                pkt.pkt_qum.qum_len = n as u32;
                pkt.pkt_qum.qum_svc_class = upkt.svc_class;
                pkt.pkt_qum.qum_qflags = QUM_F_FINALIZED;
                pkt.pkt_qum.qum_buf.doff = 0;
                pkt.pkt_qum.qum_buf.dlen = n as u32;
                pkt.pkt_link_flags = upkt.link_flags;
                pkt.pkt_headroom = upkt.headroom;
                pkt.pkt_l2_len = upkt.l2_len;
                pkt.pkt_pflags = upkt.pflags;

                let sd = &mut *self.sd_ptr(rl.sd_off, tail);
                sd.sd_md_idx = midx;
                sd.sd_flags = SD_IDX_VALID;
                sd.sd_len = n as u16;

                let next_tail = (tail + 1) % nslots;
                (*ring).ring_notify_time = now;
                tail_ptr.store(next_tail, Ordering::Release);
                delivered_any = true;
            }
            // Preserve ordering for any packets that couldn't fit yet.
            while let Some(upkt) = requeue.pop_back() {
                self.rx_queue.push_front(upkt);
            }

            for rl in &self.rx_rings {
                let ring = self.ring_ptr(rl.ring_off);
                (*ring).ring_sync_time = now;
                let head = AtomicU32::from_ptr(&raw mut (*ring).ring_head).load(Ordering::Acquire);
                let tail = AtomicU32::from_ptr(&raw mut (*ring).ring_tail).load(Ordering::Acquire);
                if head != tail {
                    any_unread = true;
                }
            }
            if self.upp {
                self.update_upp_stats();
            }

            if !self.defunct && (delivered_any || explicit_sync || !self.rx_queue.is_empty()) {
                self.clear_rx();
                if (!explicit_sync && delivered_any) || !self.rx_queue.is_empty() {
                    self.signal_rx();
                }
            }
        }

        if self.defunct && !any_unread {
            d::ENXIO_
        } else {
            0
        }
    }

    fn sync_upp_free(&mut self) -> c_int {
        if !self.upp {
            return 0;
        }
        // SAFETY: free ring lies inside mapped region.
        unsafe {
            let ring = &mut *self.ring_ptr(self.free_ring_off);
            let nslots = self.af_slots;
            let head = ptr::read_volatile(&ring.ring_head);
            let mut khead = ring.ring_khead;
            if head >= nslots || khead >= nslots {
                return d::EFAULT_;
            }
            while khead != head {
                let sd = &mut *self.sd_ptr(self.free_sd_off, khead);
                if (sd.sd_flags & SD_IDX_VALID) != 0 {
                    let midx = sd.sd_md_idx;
                    sd.sd_md_idx = OBJ_IDX_NONE;
                    sd.sd_flags &= !SD_IDX_VALID;
                    sd.sd_len = 0;
                    if midx < self.num_pkts {
                        self.reset_packet_for_user(midx);
                        self.free_pool.push_back(midx);
                    }
                }
                khead = (khead + 1) % nslots;
            }
            ring.ring_khead = khead;
            ptr::write_volatile(&mut ring.ring_tail, (khead + nslots - 1) % nslots);
            ring.ring_sync_time = monotonic_ns();
            self.update_upp_stats();
            0
        }
    }

    fn sync_upp_alloc(&mut self, purge: bool) -> c_int {
        if !self.upp {
            return 0;
        }
        // SAFETY: alloc ring lies inside mapped region.
        unsafe {
            let ring = &mut *self.ring_ptr(self.alloc_ring_off);
            let nslots = self.af_slots;
            let head = ptr::read_volatile(&ring.ring_head);
            let mut tail = ring.ring_tail;
            if head >= nslots || tail >= nslots {
                return d::EFAULT_;
            }
            ring.ring_khead = head;
            if purge {
                ring.ring_alloc_ws = 0;
            } else {
                while (tail + 1) % nslots != head {
                    let Some(midx) = self.free_pool.pop_front() else {
                        break;
                    };
                    self.reset_packet_for_user(midx);
                    let sd = &mut *self.sd_ptr(self.alloc_sd_off, tail);
                    sd.sd_md_idx = midx;
                    sd.sd_flags = SD_IDX_VALID;
                    sd.sd_len = 0;
                    tail = (tail + 1) % nslots;
                }
                ptr::write_volatile(&mut ring.ring_tail, tail);
                ring.ring_alloc_ws = nslots - 1;
            }
            ring.ring_sync_time = monotonic_ns();
            self.update_upp_stats();
            0
        }
    }

    unsafe fn update_upp_stats(&self) {
        if !self.upp {
            return;
        }
        // SAFETY: schema_ptr is mapped RW.
        unsafe {
            let schema = &mut *self.schema_ptr();
            schema.csm_upp_buf_total = u64::from(self.num_pkts);
            schema.csm_upp_buf_inuse = u64::from(self.num_pkts.saturating_sub(self.free_pool.len() as u32));
        }
    }

    fn all_rx_drained(&self) -> bool {
        // SAFETY: caller holds NX_LOCK so mapping is live.
        unsafe {
            for rl in &self.rx_rings {
                let ring = self.ring_ptr(rl.ring_off);
                let head = AtomicU32::from_ptr(&raw mut (*ring).ring_head).load(Ordering::Acquire);
                let tail = AtomicU32::from_ptr(&raw mut (*ring).ring_tail).load(Ordering::Acquire);
                if head != tail || head >= self.rx_slots {
                    return false;
                }
            }
            true
        }
    }
}

struct NexusState {
    controllers: Vec<NexusController>,
    providers: Vec<NexusProvider>,
    nexuses: Vec<NexusInstance>,
    channels: Vec<UpipeChannel>,
}

impl NexusState {
    const fn new() -> Self {
        Self { controllers: Vec::new(), providers: Vec::new(), nexuses: Vec::new(), channels: Vec::new() }
    }

    fn active_fd_count(&self) -> usize {
        self.controllers.len() + self.channels.len()
    }
}

static NX_LOCK: Global<Lock> = Global::new(Lock::new());
static NX_STATE: Global<NexusState> = Global::new(NexusState::new());
static NX_ACTIVE_FDS: AtomicUsize = AtomicUsize::new(0);
static NX_OWNER_PID: AtomicI32 = AtomicI32::new(0);
static NX_UUID_SEQ: AtomicU64 = AtomicU64::new(1);

fn current_darwin_pid() -> i32 {
    #[cfg(not(test))]
    {
        crate::proc::self_pid()
    }
    #[cfg(test)]
    {
        // SAFETY: getpid has no precondition.
        unsafe { libc::getpid() }
    }
}

/// Resets Skywalk nexus state in a forked child process (matches XNU `FP_CLOFORK` semantics:
/// child processes do not inherit open nexus controllers or stale parent locks).
pub fn reset_after_fork() {
    // SAFETY: getpid has no precondition.
    let pid = unsafe { libc::getpid() };
    // SAFETY: called in a freshly forked single-threaded child before acquiring NX_LOCK.
    unsafe {
        *NX_LOCK.get() = Lock::new();
        let st = &mut *NX_STATE.get();
        st.controllers.clear();
        st.providers.clear();
        st.nexuses.clear();
        st.channels.clear();
    }
    NX_ACTIVE_FDS.store(0, Ordering::Release);
    NX_OWNER_PID.store(pid, Ordering::Release);
}

#[inline]
fn ensure_fork_fresh() {
    // SAFETY: getpid has no precondition.
    let pid = unsafe { libc::getpid() };
    let owner = NX_OWNER_PID.load(Ordering::Acquire);
    if owner == pid {
        return;
    }
    if owner != 0 {
        reset_after_fork();
    } else {
        let _ = NX_OWNER_PID.compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire);
    }
}

#[inline]
fn lock_state() -> Hold<'static> {
    ensure_fork_fresh();
    // SAFETY: NX_LOCK lives for 'static and is only replaced in single-threaded reset_after_fork().
    Hold::new(unsafe { &*NX_LOCK.get() })
}

fn generate_uuid(tag: u32) -> [u8; 16] {
    let seq = NX_UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    // SAFETY: getpid has no precondition.
    let pid = unsafe { libc::getpid() } as u32;
    let mut u = [0u8; 16];
    u[0..4].copy_from_slice(&tag.to_be_bytes());
    u[4..8].copy_from_slice(&pid.to_be_bytes());
    u[8..16].copy_from_slice(&seq.to_be_bytes());
    u[6] = (u[6] & 0x0f) | 0x40; // RFC 4122 v4
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

fn generate_guard(uuid: &[u8; 16]) -> u64 {
    let seq = NX_UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let lo = u64::from_le_bytes(uuid[0..8].try_into().unwrap());
    let hi = u64::from_le_bytes(uuid[8..16].try_into().unwrap());
    (lo ^ hi.rotate_left(13) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)) | 1
}

/// Validates that `ctl` is an active nexus controller descriptor (`EBADF_` if invalid fd, `ENODEV_` if non-nexus fd).
fn validate_ctl_locked(st: &NexusState, ctl: c_int) -> c_int {
    if ctl < 0 {
        return d::EBADF_;
    }
    if st.controllers.iter().any(|c| c.fd == ctl) {
        return 0;
    }
    // SAFETY: F_GETFD checks whether `ctl` is an open host descriptor.
    if unsafe { libc::fcntl(ctl, libc::F_GETFD) } < 0 {
        d::EBADF_
    } else {
        d::ENODEV_
    }
}

fn validate_and_fill_params(reg: &NxprovReg) -> Result<NxprovParams, c_int> {
    let src = &reg.nxpreg_params;
    let req = reg.nxpreg_requested;

    if src.nxp_namelen == 0 || src.nxp_namelen > 64 {
        return Err(d::EINVAL_);
    }
    match src.nxp_type {
        NEXUS_TYPE_USER_PIPE | NEXUS_TYPE_FLOW_SWITCH | NEXUS_TYPE_NET_IF => {}
        _ => return Err(d::EINVAL_),
    }

    let mut p: NxprovParams = unsafe { zeroed() };
    p.nxp_name = src.nxp_name;
    p.nxp_namelen = src.nxp_namelen;
    p.nxp_type = src.nxp_type;
    p.nxp_md_type = NEXUS_META_TYPE_PACKET;
    p.nxp_md_subtype = NEXUS_META_SUBTYPE_RAW;
    p.nxp_format = src.nxp_format;

    let tx_rings = if (req & NXPREQ_TX_RINGS) != 0 {
        if src.nxp_tx_rings == 0 || src.nxp_tx_rings > NX_UPIPE_MAXRINGS {
            return Err(d::EINVAL_);
        }
        src.nxp_tx_rings
    } else {
        1
    };
    let rx_rings = if (req & NXPREQ_RX_RINGS) != 0 {
        if src.nxp_rx_rings == 0 || src.nxp_rx_rings > NX_UPIPE_MAXRINGS {
            return Err(d::EINVAL_);
        }
        src.nxp_rx_rings
    } else {
        1
    };
    if p.nxp_type == NEXUS_TYPE_USER_PIPE && tx_rings != rx_rings {
        return Err(d::EINVAL_);
    }
    p.nxp_tx_rings = tx_rings;
    p.nxp_rx_rings = rx_rings;

    let tx_slots = if (req & NXPREQ_TX_SLOTS) != 0 {
        if !(NX_UPIPE_MINSLOTS..=NX_UPIPE_MAXSLOTS).contains(&src.nxp_tx_slots) {
            return Err(d::EINVAL_);
        }
        src.nxp_tx_slots
    } else {
        NX_UPIPE_RINGSIZE
    };
    let rx_slots = if (req & NXPREQ_RX_SLOTS) != 0 {
        if !(NX_UPIPE_MINSLOTS..=NX_UPIPE_MAXSLOTS).contains(&src.nxp_rx_slots) {
            return Err(d::EINVAL_);
        }
        src.nxp_rx_slots
    } else {
        NX_UPIPE_RINGSIZE
    };
    p.nxp_tx_slots = tx_slots;
    p.nxp_rx_slots = rx_slots;

    let buf_size = if (req & NXPREQ_BUF_SIZE) != 0 {
        if src.nxp_buf_size == 0 || src.nxp_buf_size > NX_UPIPE_MAXBUFSIZE {
            return Err(d::EINVAL_);
        }
        src.nxp_buf_size.max(NX_UPIPE_MINBUFSIZE)
    } else {
        NX_UPIPE_BUFSIZE
    };
    p.nxp_buf_size = buf_size;
    p.nxp_meta_size = u32::from(SK_MD_OBJ_SIZE);

    p.nxp_stats_size = if (req & NXPREQ_STATS_SIZE) != 0 { src.nxp_stats_size } else { 0 };
    if (req & NXPREQ_PIPES) != 0 {
        if p.nxp_type != NEXUS_TYPE_USER_PIPE && src.nxp_pipes != 0 {
            return Err(d::EINVAL_);
        }
        if src.nxp_pipes > NX_UPIPE_MAXPIPES {
            return Err(d::EINVAL_);
        }
        p.nxp_pipes = src.nxp_pipes;
    }
    if (req & NXPREQ_EXTENSIONS) != 0 {
        p.nxp_extensions = src.nxp_extensions;
    }
    if (req & NXPREQ_MHINTS) != 0 {
        p.nxp_mhints = src.nxp_mhints;
    }
    if (req & NXPREQ_IFINDEX) != 0 {
        p.nxp_ifindex = src.nxp_ifindex;
    }
    if (req & NXPREQ_FLOWADV_MAX) != 0 {
        p.nxp_flowadv_max = src.nxp_flowadv_max;
    }
    if (req & NXPREQ_QMAP) != 0 {
        p.nxp_qmap = src.nxp_qmap;
    }
    if (req & NXPREQ_NEXUSADV_SIZE) != 0 {
        p.nxp_nexusadv_size = src.nxp_nexusadv_size;
    }
    p.nxp_max_frags = if (req & NXPREQ_MAX_FRAGS) != 0 {
        if src.nxp_max_frags == 0 || src.nxp_max_frags > u32::from(u16::MAX) {
            return Err(d::EINVAL_);
        }
        src.nxp_max_frags
    } else {
        1
    };
    if (req & NXPREQ_REJECT_ON_CLOSE) != 0 {
        p.nxp_reject_on_close = u32::from(src.nxp_reject_on_close != 0);
    }
    if (req & NXPREQ_LARGE_BUF_SIZE) != 0 {
        p.nxp_large_buf_size = src.nxp_large_buf_size;
    }

    let mut flags = src.nxp_flags & NXPF_MASK;
    let mut caps = NXPCAP_USER_CHANNEL;
    if (req & NXPREQ_USER_CHANNEL) != 0 {
        if (flags & NXPF_USER_CHANNEL) != 0 {
            caps |= NXPCAP_USER_CHANNEL;
        } else {
            caps &= !NXPCAP_USER_CHANNEL;
        }
    } else {
        flags |= NXPF_USER_CHANNEL;
    }
    if (req & NXPREQ_USER_PACKET_POOL) != 0 {
        if (src.nxp_capabilities & NXPCAP_USER_PACKET_POOL) != 0 {
            caps |= NXPCAP_USER_PACKET_POOL;
        } else {
            caps &= !NXPCAP_USER_PACKET_POOL;
        }
    } else if p.nxp_type != NEXUS_TYPE_USER_PIPE {
        caps |= NXPCAP_USER_PACKET_POOL;
    }
    if (req & NXPREQ_CAPABILITIES) != 0 {
        caps |= src.nxp_capabilities & (NXPCAP_CHECKSUM_PARTIAL | NXPCAP_USER_PACKET_POOL | NXPCAP_USER_CHANNEL);
    }
    p.nxp_flags = flags;
    p.nxp_capabilities = caps;
    Ok(p)
}

fn mark_nexus_channels_defunct(st: &mut NexusState, nx_uuid: &[u8; 16]) {
    for ch in &mut st.channels {
        if &ch.nx_uuid == nx_uuid {
            ch.mark_defunct();
        }
    }
}

// ---- Darwin Skywalk Nexus Controller syscalls (503..509) ------------------------------------------------------------

/// Darwin syscall 503: `int __nexus_open(struct nxctl_init *init, const uint32_t init_len)`.
pub fn nexus_open(a: &[u64]) -> Sys {
    let init_ptr = a[0];
    let init_len = a[1] as u32;
    if init_ptr == 0 || (init_len as usize) < size_of::<NxctlInit>() {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(init_ptr, size_of::<NxctlInit>() as u64) {
        return Sys::fail(d::EFAULT_);
    }
    // SAFETY: valid_guest_range verified size_of::<NxctlInit>() readable bytes.
    let mut init = unsafe { ptr::read_unaligned(init_ptr as usize as *const NxctlInit) };
    if init.ni_version != NEXUSCTL_INIT_CURRENT_VERSION {
        return Sys::fail(d::ENOTSUP_);
    }

    // Create a real host fd so Linux fd table, fcntl, close, and guarded_close_np work naturally.
    // SAFETY: creates a non-blocking CLOEXEC eventfd.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Sys::fail(d::err(errno()));
    }

    let uuid = generate_uuid(0x4e58_4354); // "NXCT"
    let guard = generate_guard(&uuid);
    init.ni_guard = guard;

    // SAFETY: valid_guest_range verified size_of::<NxctlInit>() writable bytes.
    unsafe { ptr::write_unaligned(init_ptr as usize as *mut NxctlInit, init) };

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    unsafe {
        let st = &mut *NX_STATE.get();
        st.controllers.retain(|c| c.fd != fd);
        st.controllers.push(NexusController { fd, guard, uuid });
        NX_ACTIVE_FDS.store(st.active_fd_count(), Ordering::Release);
    }
    Sys::ok(fd as u64)
}

/// Darwin syscall 504:
/// `int __nexus_register(int ctl, struct nxprov_reg *reg, uint32_t reg_len, uuid_t *prov_uuid, uint32_t prov_uuid_len)`.
pub fn nexus_register(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let reg_ptr = a[1];
    let reg_len = a[2] as u32;
    let prov_uuid_ptr = a[3];
    let prov_uuid_len = a[4] as u32;

    if reg_ptr == 0 || (reg_len as usize) < size_of::<NxprovReg>() || prov_uuid_ptr == 0 || prov_uuid_len < 16 {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(reg_ptr, size_of::<NxprovReg>() as u64) || !valid_guest_range(prov_uuid_ptr, 16) {
        return Sys::fail(d::EFAULT_);
    }

    // SAFETY: valid_guest_range verified size_of::<NxprovReg>() readable bytes.
    let reg = unsafe { ptr::read_unaligned(reg_ptr as usize as *const NxprovReg) };
    if reg.nxpreg_version != NXPROV_REG_CURRENT_VERSION {
        return Sys::fail(d::EINVAL_);
    }
    let params = match validate_and_fill_params(&reg) {
        Ok(p) => p,
        Err(e) => return Sys::fail(e),
    };

    let prov_uuid = generate_uuid(0x4e58_5052); // "NXPR"
    {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &mut *NX_STATE.get() };
        let err = validate_ctl_locked(st, ctl);
        if err != 0 {
            return Sys::fail(err);
        }
        st.providers.push(NexusProvider { uuid: prov_uuid, ctl_fd: ctl, params });
    }

    // SAFETY: valid_guest_range verified 16 writable bytes.
    unsafe { ptr::write_unaligned(prov_uuid_ptr as usize as *mut [u8; 16], prov_uuid) };
    Sys::ok(0)
}

/// Darwin syscall 505:
/// `int __nexus_deregister(int ctl, const uuid_t prov_uuid, uint32_t prov_uuid_len)`.
pub fn nexus_deregister(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let prov_uuid_ptr = a[1];
    let prov_uuid_len = a[2] as u32;

    if prov_uuid_ptr == 0 || prov_uuid_len < 16 {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(prov_uuid_ptr, 16) {
        return Sys::fail(d::EFAULT_);
    }
    // SAFETY: valid_guest_range verified 16 readable bytes.
    let prov_uuid = unsafe { ptr::read_unaligned(prov_uuid_ptr as usize as *const [u8; 16]) };
    if prov_uuid == [0u8; 16] {
        return Sys::fail(d::EINVAL_);
    }

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &mut *NX_STATE.get() };
    let err = validate_ctl_locked(st, ctl);
    if err != 0 {
        return Sys::fail(err);
    }
    let Some(pos) = st.providers.iter().position(|p| p.ctl_fd == ctl && p.uuid == prov_uuid) else {
        return Sys::fail(d::ENOENT_);
    };
    st.providers.swap_remove(pos);

    let mut removed_nexuses = Vec::new();
    st.nexuses.retain(|nx| {
        if nx.prov_uuid == prov_uuid {
            removed_nexuses.push(nx.uuid);
            false
        } else {
            true
        }
    });
    for nx_uuid in &removed_nexuses {
        mark_nexus_channels_defunct(st, nx_uuid);
    }
    Sys::ok(0)
}

/// Darwin syscall 506:
/// `int __nexus_create(int ctl, const uuid_t prov_uuid, uint32_t prov_uuid_len, uuid_t *nx_uuid, uint32_t nx_uuid_len)`.
pub fn nexus_create(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let prov_uuid_ptr = a[1];
    let prov_uuid_len = a[2] as u32;
    let nx_uuid_ptr = a[3];
    let nx_uuid_len = a[4] as u32;

    if prov_uuid_ptr == 0 || prov_uuid_len < 16 || nx_uuid_ptr == 0 || nx_uuid_len < 16 {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(prov_uuid_ptr, 16) || !valid_guest_range(nx_uuid_ptr, 16) {
        return Sys::fail(d::EFAULT_);
    }
    // SAFETY: valid_guest_range verified 16 readable bytes.
    let prov_uuid = unsafe { ptr::read_unaligned(prov_uuid_ptr as usize as *const [u8; 16]) };
    if prov_uuid == [0u8; 16] {
        return Sys::fail(d::EINVAL_);
    }

    let nx_uuid = generate_uuid(0x4e58_494e); // "NXIN"
    {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &mut *NX_STATE.get() };
        let err = validate_ctl_locked(st, ctl);
        if err != 0 {
            return Sys::fail(err);
        }
        let Some(prov) = st.providers.iter().find(|p| p.ctl_fd == ctl && p.uuid == prov_uuid) else {
            return Sys::fail(d::ENOENT_);
        };
        let params = prov.params;
        st.nexuses.push(NexusInstance {
            uuid: nx_uuid,
            prov_uuid,
            ctl_fd: ctl,
            params,
            bindings: BTreeMap::new(),
            pending: BTreeMap::new(),
        });
    }

    // SAFETY: valid_guest_range verified 16 writable bytes.
    unsafe { ptr::write_unaligned(nx_uuid_ptr as usize as *mut [u8; 16], nx_uuid) };
    Sys::ok(0)
}

/// Darwin syscall 507:
/// `int __nexus_destroy(int ctl, const uuid_t nx_uuid, uint32_t nx_uuid_len)`.
pub fn nexus_destroy(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let nx_uuid_ptr = a[1];
    let nx_uuid_len = a[2] as u32;

    if nx_uuid_ptr == 0 || nx_uuid_len < 16 {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(nx_uuid_ptr, 16) {
        return Sys::fail(d::EFAULT_);
    }
    // SAFETY: valid_guest_range verified 16 readable bytes.
    let nx_uuid = unsafe { ptr::read_unaligned(nx_uuid_ptr as usize as *const [u8; 16]) };
    if nx_uuid == [0u8; 16] {
        return Sys::fail(d::EINVAL_);
    }

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &mut *NX_STATE.get() };
    let err = validate_ctl_locked(st, ctl);
    if err != 0 {
        return Sys::fail(err);
    }
    let Some(pos) = st.nexuses.iter().position(|nx| nx.ctl_fd == ctl && nx.uuid == nx_uuid) else {
        return Sys::fail(d::ENOENT_);
    };
    st.nexuses.swap_remove(pos);
    mark_nexus_channels_defunct(st, &nx_uuid);
    Sys::ok(0)
}

/// Darwin syscall 508:
/// `int __nexus_get_opt(int ctl, const uint32_t opt, void *aoptval, uint32_t *aoptlen)`.
pub fn nexus_get_opt(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let opt = a[1] as u32;
    let val_ptr = a[2];
    let len_ptr = a[3];

    if len_ptr == 0 {
        return Sys::fail(d::EINVAL_);
    }
    if !valid_guest_range(len_ptr, size_of::<u32>() as u64) {
        return Sys::fail(d::EFAULT_);
    }
    let optlen = if val_ptr != 0 {
        // SAFETY: valid_guest_range verified 4 readable bytes.
        unsafe { ptr::read_unaligned(len_ptr as usize as *const u32) }
    } else {
        0
    };

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &*NX_STATE.get() };
    let err = validate_ctl_locked(st, ctl);
    if err != 0 {
        return Sys::fail(err);
    }
    if val_ptr == 0 {
        return Sys::fail(d::EINVAL_);
    }

    match opt {
        NXOPT_NEXUS_PROV_ENTRY => {
            let need = size_of::<NxprovRegEnt>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let mut nre = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxprovRegEnt) };
            if nre.npre_prov_uuid == [0u8; 16] {
                return Sys::fail(d::EINVAL_);
            }
            let Some(prov) = st.providers.iter().find(|p| p.ctl_fd == ctl && p.uuid == nre.npre_prov_uuid) else {
                return Sys::fail(d::ENOENT_);
            };
            nre.npre_prov_params = prov.params;
            // SAFETY: valid_guest_range verified `need` writable bytes and 4 writable bytes for len_ptr.
            unsafe {
                ptr::write_unaligned(val_ptr as usize as *mut NxprovRegEnt, nre);
                ptr::write_unaligned(len_ptr as usize as *mut u32, need as u32);
            }
            Sys::ok(0)
        }
        NXOPT_NEXUS_PROV_LIST => {
            let need = size_of::<NxprovListReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let mut req = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxprovListReq) };
            let matching: Vec<&NexusProvider> = st.providers.iter().filter(|p| p.ctl_fd == ctl).collect();
            if matching.is_empty() {
                return Sys::fail(d::ENOENT_);
            }
            let max_copy = (req.nrl_num_regs as usize).min(MAX_NUM_REG_ENTRIES);
            if req.nrl_regs != 0 && max_copy > 0 {
                let to_copy = matching.len().min(max_copy);
                let bytes = (to_copy * size_of::<NxprovRegEnt>()) as u64;
                if !valid_guest_range(req.nrl_regs, bytes) {
                    return Sys::fail(d::EFAULT_);
                }
                for (i, prov) in matching.iter().take(to_copy).enumerate() {
                    let ent = NxprovRegEnt { npre_prov_uuid: prov.uuid, npre_prov_params: prov.params };
                    // SAFETY: valid_guest_range verified the full destination array.
                    unsafe {
                        ptr::write_unaligned((req.nrl_regs as usize as *mut NxprovRegEnt).add(i), ent);
                    }
                }
                req.nrl_num_regs = to_copy as u32;
            } else {
                req.nrl_num_regs = matching.len() as u32;
            }
            // SAFETY: valid_guest_range verified val_ptr and len_ptr.
            unsafe {
                ptr::write_unaligned(val_ptr as usize as *mut NxprovListReq, req);
                ptr::write_unaligned(len_ptr as usize as *mut u32, need as u32);
            }
            Sys::ok(0)
        }
        NXOPT_NEXUS_LIST => {
            let need = size_of::<NxListReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let mut req = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxListReq) };
            if req.nl_prov_uuid == [0u8; 16] {
                return Sys::fail(d::EINVAL_);
            }
            if !st.providers.iter().any(|p| p.ctl_fd == ctl && p.uuid == req.nl_prov_uuid) {
                return Sys::fail(d::ENOENT_);
            }
            let uuids: Vec<[u8; 16]> =
                st.nexuses.iter().filter(|nx| nx.prov_uuid == req.nl_prov_uuid).map(|nx| nx.uuid).collect();
            let max_copy = (req.nl_num_nx_uuids as usize).min(MAX_NUM_NX_UUIDS);
            if req.nl_nx_uuids != 0 && max_copy > 0 {
                let to_copy = uuids.len().min(max_copy);
                if to_copy > 0 {
                    let bytes = (to_copy * 16) as u64;
                    if !valid_guest_range(req.nl_nx_uuids, bytes) {
                        return Sys::fail(d::EFAULT_);
                    }
                    for (i, u) in uuids.iter().take(to_copy).enumerate() {
                        // SAFETY: valid_guest_range verified destination array.
                        unsafe {
                            ptr::write_unaligned((req.nl_nx_uuids as usize as *mut [u8; 16]).add(i), *u);
                        }
                    }
                }
            }
            req.nl_num_nx_uuids = uuids.len() as u32;
            // SAFETY: valid_guest_range verified val_ptr and len_ptr.
            unsafe {
                ptr::write_unaligned(val_ptr as usize as *mut NxListReq, req);
                ptr::write_unaligned(len_ptr as usize as *mut u32, need as u32);
            }
            Sys::ok(0)
        }
        NXOPT_CHANNEL_LIST => {
            let need = size_of::<ChListReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let mut req = unsafe { ptr::read_unaligned(val_ptr as usize as *const ChListReq) };
            if req.cl_nx_uuid == [0u8; 16] {
                return Sys::fail(d::EINVAL_);
            }
            if !st.nexuses.iter().any(|nx| nx.ctl_fd == ctl && nx.uuid == req.cl_nx_uuid) {
                return Sys::fail(d::ENOENT_);
            }
            let uuids: Vec<[u8; 16]> =
                st.channels.iter().filter(|c| c.nx_uuid == req.cl_nx_uuid).map(|c| c.ch_uuid).collect();
            let max_copy = (req.cl_num_ch_uuids as usize).min(MAX_NUM_CH_UUIDS);
            if req.cl_ch_uuids != 0 && max_copy > 0 {
                let to_copy = uuids.len().min(max_copy);
                if to_copy > 0 {
                    let bytes = (to_copy * 16) as u64;
                    if !valid_guest_range(req.cl_ch_uuids, bytes) {
                        return Sys::fail(d::EFAULT_);
                    }
                    for (i, u) in uuids.iter().take(to_copy).enumerate() {
                        // SAFETY: valid_guest_range verified destination array.
                        unsafe {
                            ptr::write_unaligned((req.cl_ch_uuids as usize as *mut [u8; 16]).add(i), *u);
                        }
                    }
                }
            }
            req.cl_num_ch_uuids = uuids.len() as u32;
            // SAFETY: valid_guest_range verified val_ptr and len_ptr.
            unsafe {
                ptr::write_unaligned(val_ptr as usize as *mut ChListReq, req);
                ptr::write_unaligned(len_ptr as usize as *mut u32, need as u32);
            }
            Sys::ok(0)
        }
        _ => Sys::fail(d::ENOPROTOOPT_),
    }
}

/// Darwin syscall 509:
/// `int __nexus_set_opt(int ctl, const uint32_t opt, const void *aoptval, const uint32_t optlen)`.
pub fn nexus_set_opt(a: &[u64]) -> Sys {
    let ctl = a[0] as c_int;
    let opt = a[1] as u32;
    let val_ptr = a[2];
    let optlen = a[3] as u32;

    if val_ptr == 0 {
        return Sys::fail(d::EINVAL_);
    }

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &mut *NX_STATE.get() };
    let shared_ctl = ctl == OS_NEXUS_SHARED_USER_CONTROLLER_FD;
    if !shared_ctl {
        let err = validate_ctl_locked(st, ctl);
        if err != 0 {
            return Sys::fail(err);
        }
    }

    match opt {
        NXOPT_NEXUS_BIND => {
            if shared_ctl {
                return Sys::fail(d::ENOENT_);
            }
            let need = size_of::<NxBindReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let mut nbr = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxBindReq) };
            if nbr.nb_nx_uuid == [0u8; 16] {
                return Sys::fail(d::EINVAL_);
            }
            let flags = nbr.nb_flags & NBR_MATCH_MASK;
            if flags == 0 {
                return Sys::fail(d::EINVAL_);
            }
            let m_pid = (flags & NBR_MATCH_PID) != 0;
            let m_exec = (flags & NBR_MATCH_EXEC_UUID) != 0;
            let m_key = (flags & NBR_MATCH_KEY) != 0;

            if (m_pid || (m_exec && nbr.nb_exec_uuid == [0u8; 16])) && nbr.nb_pid <= 0 {
                return Sys::fail(d::ESRCH_);
            }
            let mut key = Vec::new();
            if m_key {
                if nbr.nb_key_len == 0 || nbr.nb_key_len > NEXUS_MAX_KEY_LEN || nbr.nb_key == 0 {
                    return Sys::fail(d::EINVAL_);
                }
                if !valid_guest_range(nbr.nb_key, u64::from(nbr.nb_key_len)) {
                    return Sys::fail(d::EFAULT_);
                }
                key.resize(nbr.nb_key_len as usize, 0);
                // SAFETY: valid_guest_range verified nb_key_len readable bytes.
                unsafe {
                    ptr::copy_nonoverlapping(nbr.nb_key as usize as *const u8, key.as_mut_ptr(), key.len());
                }
            }

            let Some(nx) = st.nexuses.iter_mut().find(|nx| nx.ctl_fd == ctl && nx.uuid == nbr.nb_nx_uuid) else {
                return Sys::fail(d::ENOENT_);
            };
            if nx.is_anonymous() {
                return Sys::fail(d::ENXIO_);
            }
            let max_ports = nx.max_ports();
            let port = if nbr.nb_port == NEXUS_PORT_ANY {
                let Some(free_port) = (0..max_ports).find(|p| !nx.bindings.contains_key(p)) else {
                    return Sys::fail(d::ENOSPC_);
                };
                nbr.nb_port = free_port;
                free_port
            } else {
                if nbr.nb_port >= max_ports {
                    return Sys::fail(d::EDOM_);
                }
                if nx.bindings.contains_key(&nbr.nb_port) {
                    return Sys::fail(d::EEXIST_);
                }
                nbr.nb_port
            };

            nx.bindings.insert(port, NexusPortBind { flags, pid: nbr.nb_pid, exec_uuid: nbr.nb_exec_uuid, key });
            // Write back in case NEXUS_PORT_ANY allocated a port.
            // SAFETY: valid_guest_range verified `need` writable bytes.
            unsafe { ptr::write_unaligned(val_ptr as usize as *mut NxBindReq, nbr) };
            Sys::ok(0)
        }
        NXOPT_NEXUS_UNBIND => {
            if shared_ctl {
                return Sys::fail(d::ENOENT_);
            }
            let need = size_of::<NxUnbindReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let nur = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxUnbindReq) };
            if nur.nu_nx_uuid == [0u8; 16] || nur.nu_port == NEXUS_PORT_ANY {
                return Sys::fail(d::EINVAL_);
            }
            let Some(nx) = st.nexuses.iter_mut().find(|nx| nx.ctl_fd == ctl && nx.uuid == nur.nu_nx_uuid) else {
                return Sys::fail(d::ENOENT_);
            };
            if nx.is_anonymous() {
                return Sys::fail(d::ENXIO_);
            }
            if nur.nu_port >= nx.max_ports() {
                return Sys::fail(d::EDOM_);
            }
            if nx.bindings.remove(&nur.nu_port).is_none() {
                return Sys::fail(d::ENOENT_);
            }
            Sys::ok(0)
        }
        NXOPT_NEXUS_CONFIG => {
            let need = size_of::<NxCfgReq>();
            if (optlen as usize) < need {
                return Sys::fail(d::EINVAL_);
            }
            if !valid_guest_range(val_ptr, need as u64) {
                return Sys::fail(d::EFAULT_);
            }
            // SAFETY: valid_guest_range verified `need` bytes.
            let ncr = unsafe { ptr::read_unaligned(val_ptr as usize as *const NxCfgReq) };
            if ncr.nc_nx_uuid == [0u8; 16] {
                return Sys::fail(d::EINVAL_);
            }
            let exists = st.nexuses.iter().any(|nx| (shared_ctl || nx.ctl_fd == ctl) && nx.uuid == ncr.nc_nx_uuid);
            if !exists {
                return Sys::fail(d::ENOENT_);
            }
            if ncr.nc_cmd == NXCFG_CMD_ATTACH
                && ncr.nc_req != 0
                && (ncr.nc_req_len as usize) >= size_of::<NxSpecReq>()
                && valid_guest_range(ncr.nc_req, size_of::<NxSpecReq>() as u64)
            {
                // Populate a synthetic attached-interface UUID for callers expecting non-null output.
                // SAFETY: valid_guest_range verified NxSpecReq writable bytes.
                unsafe {
                    let mut spec = ptr::read_unaligned(ncr.nc_req as usize as *const NxSpecReq);
                    spec.nsr_if_uuid = generate_uuid(0x4e58_4946); // "NXIF"
                    ptr::write_unaligned(ncr.nc_req as usize as *mut NxSpecReq, spec);
                }
            }
            Sys::ok(0)
        }
        _ => Sys::fail(d::ENOPROTOOPT_),
    }
}

// ---- User-pipe channel integration (called from `bt.rs` channel syscalls `510..514`) --------------------------------

/// Attempts to open a Skywalk channel against a nexus instance created via `__nexus_create`.
/// Returns `None` if `init.ci_nx_uuid` is not owned by `skywalk_nexus` (allowing `bt.rs` to handle
/// `com.apple.uart.sk.bluetooth` kernel-pipe UUIDs unchanged).
pub fn try_channel_open(init: &mut ChInit, init_ptr: u64) -> Option<Sys> {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return None;
    }

    // Read optional client key before taking NX_LOCK.
    let mut client_key = Vec::new();
    if init.ci_key_len > 0 {
        if init.ci_key_len > NEXUS_MAX_KEY_LEN || init.ci_key == 0 {
            // Only reject if this UUID actually belongs to us; check below under lock.
        } else if valid_guest_range(init.ci_key, u64::from(init.ci_key_len)) {
            client_key.resize(init.ci_key_len as usize, 0);
            // SAFETY: valid_guest_range verified ci_key_len readable bytes.
            unsafe {
                ptr::copy_nonoverlapping(init.ci_key as usize as *const u8, client_key.as_mut_ptr(), client_key.len());
            }
        }
    }

    let (params, port, pending_packets) = {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &mut *NX_STATE.get() };
        let nx = st.nexuses.iter_mut().find(|nx| nx.uuid == init.ci_nx_uuid)?;

        if init.ci_key_len > NEXUS_MAX_KEY_LEN {
            return Some(Sys::fail(d::EINVAL_));
        }
        if init.ci_key_len > 0 && client_key.len() != init.ci_key_len as usize {
            return Some(Sys::fail(d::EFAULT_));
        }
        if (init.ci_ch_mode & (CHMODE_EVENT_RING | CHMODE_LOW_LATENCY)) != 0 {
            return Some(Sys::fail(d::ENOTSUP_));
        }
        if init.ci_nx_port >= nx.max_ports() {
            return Some(Sys::fail(d::EINVAL_));
        }

        // Verify port credentials for non-anonymous providers.
        if !nx.is_anonymous() {
            let Some(bind) = nx.bindings.get(&init.ci_nx_port) else {
                return Some(Sys::fail(d::EACCES_));
            };
            if (bind.flags & NBR_MATCH_KEY) != 0 && client_key != bind.key {
                return Some(Sys::fail(d::EACCES_));
            }
            if (bind.flags & NBR_MATCH_PID) != 0 {
                let caller_pid = current_darwin_pid();
                if caller_pid > 0 && bind.pid > 0 && bind.pid != caller_pid {
                    return Some(Sys::fail(d::EACCES_));
                }
            }
        }

        let n_tx_total = nx.params.nxp_tx_rings.clamp(1, NX_UPIPE_MAXRINGS);
        let n_rx_total = nx.params.nxp_rx_rings.clamp(1, NX_UPIPE_MAXRINGS);
        if init.ci_ch_ring_id != CHANNEL_RING_ID_ANY && init.ci_ch_ring_id >= n_tx_total.min(n_rx_total) {
            return Some(Sys::fail(d::EINVAL_));
        }

        // Reject duplicate non-defunct open on the same (nx_uuid, port, ring_id).
        if st.channels.iter().any(|c| {
            !c.defunct
                && c.nx_uuid == init.ci_nx_uuid
                && c.port == init.ci_nx_port
                && (init.ci_ch_ring_id == CHANNEL_RING_ID_ANY
                    || c.cinfo.cinfo_ch_ring_id == CHANNEL_RING_ID_ANY
                    || c.cinfo.cinfo_ch_ring_id == init.ci_ch_ring_id)
        }) {
            return Some(Sys::fail(d::EBUSY_));
        }

        let pending = nx.pending.remove(&init.ci_nx_port).unwrap_or_default();
        (nx.params, init.ci_nx_port, pending)
    };

    let upp = (init.ci_ch_mode & CHMODE_USER_PACKET_POOL) != 0;
    let total_tx_rings = params.nxp_tx_rings.clamp(1, NX_UPIPE_MAXRINGS);
    let total_rx_rings = params.nxp_rx_rings.clamp(1, NX_UPIPE_MAXRINGS);
    let (first_tx, last_tx, first_rx, last_rx) = if init.ci_ch_ring_id == CHANNEL_RING_ID_ANY {
        (0u32, total_tx_rings - 1, 0u32, total_rx_rings - 1)
    } else {
        (init.ci_ch_ring_id, init.ci_ch_ring_id, init.ci_ch_ring_id, init.ci_ch_ring_id)
    };
    let n_tx = (last_tx - first_tx + 1) as usize;
    let n_rx = (last_rx - first_rx + 1) as usize;

    let buf_size = params.nxp_buf_size.clamp(NX_UPIPE_MINBUFSIZE, NX_UPIPE_MAXBUFSIZE);
    let tx_slots = params.nxp_tx_slots.clamp(NX_UPIPE_MINSLOTS, NX_UPIPE_MAXSLOTS);
    let rx_slots = params.nxp_rx_slots.clamp(NX_UPIPE_MINSLOTS, NX_UPIPE_MAXSLOTS);
    let total_io_slots = (n_tx as u32) * tx_slots + (n_rx as u32) * rx_slots;
    let af_slots = if upp { (total_io_slots * 2).clamp(32, 4096) } else { 0 };
    let num_pkts = if upp { total_io_slots + af_slots } else { total_io_slots };
    let total_rings = n_tx + n_rx + if upp { 2 } else { 0 };

    // Contiguous 64-byte-aligned Skywalk shared-memory layout (identical to `bt.rs` & XNU 12377).
    let schema_end = align64((size_of::<UserChannelSchemaHdr>() + total_rings * size_of::<RingOfs>()) as u64);
    let ring_stride = 128u64;
    let sd_base_start = schema_end + (total_rings as u64) * ring_stride;

    let mut cur_ring_off = schema_end;
    let mut cur_sd_off = sd_base_start;

    let mut tx_rings = Vec::with_capacity(n_tx);
    for i in 0..n_tx {
        tx_rings.push(RingLayout { ring_off: cur_ring_off, sd_off: cur_sd_off, ring_id: (first_tx + i as u32) as u16 });
        cur_ring_off += ring_stride;
        cur_sd_off = align64(cur_sd_off + u64::from(tx_slots) * size_of::<UserSlotDesc>() as u64);
    }
    let mut rx_rings = Vec::with_capacity(n_rx);
    for i in 0..n_rx {
        rx_rings.push(RingLayout { ring_off: cur_ring_off, sd_off: cur_sd_off, ring_id: (first_rx + i as u32) as u16 });
        cur_ring_off += ring_stride;
        cur_sd_off = align64(cur_sd_off + u64::from(rx_slots) * size_of::<UserSlotDesc>() as u64);
    }
    let (alloc_ring_off, free_ring_off, alloc_sd_off, free_sd_off, md_region_off) = if upp {
        let a_ring = cur_ring_off;
        let f_ring = a_ring + ring_stride;
        let a_sd = cur_sd_off;
        let f_sd = align64(a_sd + u64::from(af_slots) * size_of::<UserSlotDesc>() as u64);
        let m_off = align64(f_sd + u64::from(af_slots) * size_of::<UserSlotDesc>() as u64);
        (a_ring, f_ring, a_sd, f_sd, m_off)
    } else {
        (0, 0, 0, 0, cur_sd_off)
    };
    let buf_region_off = align64(md_region_off + u64::from(num_pkts) * u64::from(SK_MD_OBJ_SIZE));
    let total_bytes = buf_region_off + u64::from(num_pkts) * u64::from(buf_size);

    let mut pair = [-1 as c_int; 2];
    // SAFETY: creates non-blocking CLOEXEC Unix stream socketpair for kevent/poll notifications.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
            pair.as_mut_ptr(),
        )
    } != 0
    {
        return Some(Sys::fail(d::err(errno())));
    }
    let chan_fd = pair[0];
    let wake_wr = move_fd_high(pair[1]);

    let Some((mem_base, mem_map_size)) = (unsafe { map_skywalk_region(total_bytes) }) else {
        // SAFETY: closes socketpair on mapping failure.
        unsafe {
            libc::close(chan_fd);
            libc::close(wake_wr);
        }
        return Some(Sys::fail(d::ENOMEM_));
    };

    let ch_uuid = generate_uuid(0x4e58_4348); // "NXCH"
    let guard = generate_guard(&ch_uuid);

    let mut prov_params = params;
    prov_params.nxp_md_type = NEXUS_META_TYPE_PACKET;
    prov_params.nxp_md_subtype = NEXUS_META_SUBTYPE_RAW;
    prov_params.nxp_buf_size = buf_size;
    prov_params.nxp_tx_slots = tx_slots;
    prov_params.nxp_rx_slots = rx_slots;
    prov_params.nxp_meta_size = u32::from(SK_MD_OBJ_SIZE);
    if prov_params.nxp_max_frags == 0 {
        prov_params.nxp_max_frags = 1;
    }
    if upp {
        prov_params.nxp_capabilities |= NXPCAP_USER_PACKET_POOL;
    }

    let cinfo = ChInfo {
        cinfo_ch_id: ch_uuid,
        cinfo_ch_mode: init.ci_ch_mode,
        cinfo_ch_ring_id: init.ci_ch_ring_id,
        cinfo_nxprov_params: prov_params,
        cinfo_nx_uuid: init.ci_nx_uuid,
        cinfo_nx_port: port,
        cinfo_num_bufs: num_pkts,
        cinfo_mem_map_size: mem_map_size,
        cinfo_mem_base: mem_base,
        cinfo_schema_offset: 0,
        cinfo_first_tx_ring: first_tx,
        cinfo_last_tx_ring: last_tx,
        cinfo_first_rx_ring: first_rx,
        cinfo_last_rx_ring: last_rx,
        cinfo_tx_lowat: init.ci_tx_lowat,
        cinfo_rx_lowat: init.ci_rx_lowat,
    };

    let mut ch = UpipeChannel {
        chan_fd,
        wake_wr,
        guard,
        ch_uuid,
        nx_uuid: init.ci_nx_uuid,
        port,
        upp,
        defunct: false,
        buf_size,
        tx_slots,
        rx_slots,
        af_slots,
        num_pkts,
        mem_base,
        mem_map_size,
        tx_rings,
        rx_rings,
        alloc_ring_off,
        free_ring_off,
        alloc_sd_off,
        free_sd_off,
        md_region_off,
        buf_region_off,
        free_pool: VecDeque::new(),
        rx_queue: pending_packets,
        cinfo,
    };

    // Populate shared-memory schema, rings, slot descriptors, and packet metadata.
    // SAFETY: mem_base..mem_base+mem_map_size is freshly mapped RW and sized for all regions.
    unsafe {
        let mut schema: UserChannelSchemaHdr = zeroed();
        schema.csm_ver = CSM_CURRENT_VERSION;
        schema.csm_flags = CSM_ACTIVE;
        let kname = b"Darwin OneiOS ikernel";
        schema.csm_kern_name[..kname.len()].copy_from_slice(kname);
        schema.csm_kern_uuid = ch_uuid;
        schema.csm_upp_buf_total = if upp { u64::from(num_pkts) } else { 0 };
        schema.csm_tx_rings = n_tx as u32;
        schema.csm_rx_rings = n_rx as u32;
        schema.csm_allocator_ring_pairs = if upp { 1 } else { 0 };
        schema.csm_md_redzone_cookie = SK_MD_REDZONE_COOKIE;
        schema.csm_md_type = NEXUS_META_TYPE_PACKET;
        schema.csm_md_subtype = NEXUS_META_SUBTYPE_RAW;
        ptr::write(ch.schema_ptr(), schema);

        let ring_ofs_ptr = (mem_base + size_of::<UserChannelSchemaHdr>() as u64) as usize as *mut RingOfs;
        let mut idx = 0usize;
        for rl in &ch.tx_rings {
            ptr::write(ring_ofs_ptr.add(idx), RingOfs { ring_off: rl.ring_off, sd_off: rl.sd_off });
            idx += 1;
        }
        for rl in &ch.rx_rings {
            ptr::write(ring_ofs_ptr.add(idx), RingOfs { ring_off: rl.ring_off, sd_off: rl.sd_off });
            idx += 1;
        }
        if upp {
            ptr::write(ring_ofs_ptr.add(idx), RingOfs { ring_off: alloc_ring_off, sd_off: alloc_sd_off });
            ptr::write(ring_ofs_ptr.add(idx + 1), RingOfs { ring_off: free_ring_off, sd_off: free_sd_off });
        }

        let make_ring =
            |ring_off: u64, sd_off: u64, nslots: u32, kind: u16, ring_id: u16, head: u32, tail: u32| UserChannelRing {
                ring_head: head,
                ring_tail: tail,
                ring_khead: head,
                ring_num_slots: nslots,
                ring_def_buf_size: buf_size,
                ring_large_buf_size: 0,
                ring_md_size: SK_MD_OBJ_SIZE,
                ring_bft_size: 0,
                ring_id,
                ring_kind: kind,
                ring_def_buf_base: buf_region_off - ring_off,
                ring_large_buf_base: 0,
                ring_md_base: md_region_off - ring_off,
                ring_sd_base: sd_off - ring_off,
                ring_bft_base: 0,
                ring_sync_time: monotonic_ns(),
                ring_notify_time: 0,
                ring_alloc_ws: if kind == CR_KIND_ALLOC { nslots.saturating_sub(1) } else { 0 },
                ring_alloc_buf_ws: 0,
            };

        for rl in &ch.tx_rings {
            ptr::write(
                ch.ring_ptr(rl.ring_off),
                make_ring(rl.ring_off, rl.sd_off, tx_slots, CR_KIND_TX, rl.ring_id, 0, tx_slots - 1),
            );
        }
        for rl in &ch.rx_rings {
            ptr::write(
                ch.ring_ptr(rl.ring_off),
                make_ring(rl.ring_off, rl.sd_off, rx_slots, CR_KIND_RX, rl.ring_id, 0, 0),
            );
        }

        for midx in 0..num_pkts {
            ch.init_packet(midx);
        }

        if upp {
            for rl in &ch.tx_rings {
                for i in 0..tx_slots {
                    ptr::write(
                        ch.sd_ptr(rl.sd_off, i),
                        UserSlotDesc { sd_md_idx: OBJ_IDX_NONE, sd_flags: 0, sd_len: 0 },
                    );
                }
            }
            for rl in &ch.rx_rings {
                for i in 0..rx_slots {
                    ptr::write(
                        ch.sd_ptr(rl.sd_off, i),
                        UserSlotDesc { sd_md_idx: OBJ_IDX_NONE, sd_flags: 0, sd_len: 0 },
                    );
                }
            }
            for midx in 0..num_pkts {
                ch.free_pool.push_back(midx);
            }
            let prefill = (af_slots - 1).min(num_pkts / 2);
            for i in 0..af_slots {
                if i < prefill {
                    let midx = ch.free_pool.pop_front().unwrap();
                    ptr::write(
                        ch.sd_ptr(alloc_sd_off, i),
                        UserSlotDesc { sd_md_idx: midx, sd_flags: SD_IDX_VALID, sd_len: 0 },
                    );
                } else {
                    ptr::write(
                        ch.sd_ptr(alloc_sd_off, i),
                        UserSlotDesc { sd_md_idx: OBJ_IDX_NONE, sd_flags: 0, sd_len: 0 },
                    );
                }
                ptr::write(ch.sd_ptr(free_sd_off, i), UserSlotDesc { sd_md_idx: OBJ_IDX_NONE, sd_flags: 0, sd_len: 0 });
            }
            ptr::write(
                ch.ring_ptr(alloc_ring_off),
                make_ring(alloc_ring_off, alloc_sd_off, af_slots, CR_KIND_ALLOC, 0, 0, prefill),
            );
            ptr::write(
                ch.ring_ptr(free_ring_off),
                make_ring(free_ring_off, free_sd_off, af_slots, CR_KIND_FREE, 0, 0, af_slots - 1),
            );
            ch.update_upp_stats();
        } else {
            for (ridx, rl) in ch.tx_rings.iter().enumerate() {
                for i in 0..tx_slots {
                    let midx = ch.non_upp_tx_midx(ridx, i);
                    ptr::write(
                        ch.sd_ptr(rl.sd_off, i),
                        UserSlotDesc { sd_md_idx: midx, sd_flags: SD_IDX_VALID, sd_len: 0 },
                    );
                }
            }
            for (ridx, rl) in ch.rx_rings.iter().enumerate() {
                for i in 0..rx_slots {
                    let midx = ch.non_upp_rx_midx(ridx, i);
                    ptr::write(
                        ch.sd_ptr(rl.sd_off, i),
                        UserSlotDesc { sd_md_idx: midx, sd_flags: SD_IDX_VALID, sd_len: 0 },
                    );
                }
            }
        }
        core::sync::atomic::fence(Ordering::SeqCst);
    }

    init.ci_guard = guard;
    init.ci_key = 0;
    // SAFETY: caller verified `init_ptr` covers size_of::<ChInit>() writable bytes.
    unsafe { ptr::write_unaligned(init_ptr as usize as *mut ChInit, *init) };

    if !ch.rx_queue.is_empty() {
        ch.publish_rx(false);
    }

    {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &mut *NX_STATE.get() };
        st.channels.push(ch);
        NX_ACTIVE_FDS.store(st.active_fd_count(), Ordering::Release);
    }

    Some(Sys::ok(chan_fd as u64))
}

/// Handles `__channel_get_info` (511) for user-pipe channels. Returns `None` if `fd` is not a user-pipe channel.
pub fn try_channel_get_info(a: &[u64]) -> Option<Sys> {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return None;
    }
    let fd = a[0] as c_int;
    let cinfo_ptr = a[1];
    let cinfolen = a[2] as u32;

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &*NX_STATE.get() };
    let ch = st.channels.iter().find(|c| c.chan_fd == fd)?;
    if (cinfolen as usize) < size_of::<ChInfo>() || !valid_guest_range(cinfo_ptr, size_of::<ChInfo>() as u64) {
        return Some(Sys::fail(d::EINVAL_));
    }
    // SAFETY: valid_guest_range verified size_of::<ChInfo>() writable bytes.
    unsafe { ptr::write_unaligned(cinfo_ptr as usize as *mut ChInfo, ch.cinfo) };
    Some(Sys::ok(0))
}

/// Handles `__channel_sync` (512) for user-pipe channels. Returns `None` if `fd` is not a user-pipe channel.
pub fn try_channel_sync(a: &[u64]) -> Option<Sys> {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return None;
    }
    let fd = a[0] as c_int;
    let mode = a[1] as u32;
    let flags = a[2] as u32;

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &mut *NX_STATE.get() };
    let idx = st.channels.iter().position(|c| c.chan_fd == fd)?;

    if !matches!(mode, CHANNEL_SYNC_TX | CHANNEL_SYNC_RX | CHANNEL_SYNC_UPP) {
        return Some(Sys::fail(d::EINVAL_));
    }
    if !st.channels[idx].upp && (flags & (CHANNEL_SYNCF_ALLOC | CHANNEL_SYNCF_FREE | CHANNEL_SYNCF_ALLOC_BUF)) != 0 {
        return Some(Sys::fail(d::EINVAL_));
    }

    let mut err = 0;
    match mode {
        CHANNEL_SYNC_TX => {
            let mut tx_packets = Vec::new();
            let nx_uuid = st.channels[idx].nx_uuid;
            let src_port = st.channels[idx].port;
            err = st.channels[idx].drain_tx(&mut tx_packets);
            if err == 0 && !tx_packets.is_empty() {
                let peer_port = src_port ^ 1;
                if let Some(peer) = st
                    .channels
                    .iter_mut()
                    .find(|c| !c.defunct && c.nx_uuid == nx_uuid && c.port == peer_port && c.chan_fd != fd)
                {
                    for pkt in tx_packets {
                        peer.push_rx(pkt);
                    }
                    let _ = peer.publish_rx(false);
                } else if let Some(nx) = st.nexuses.iter_mut().find(|nx| nx.uuid == nx_uuid) {
                    // Peer not open yet: keep bounded pending queue so a peer opening shortly sees them,
                    // while TX never blocks or grows unboundedly.
                    let q = nx.pending.entry(peer_port).or_default();
                    for pkt in tx_packets {
                        if q.len() >= UPIPE_PENDING_MAX {
                            q.pop_front();
                        }
                        q.push_back(pkt);
                    }
                }
            }
        }
        CHANNEL_SYNC_RX => {
            err = st.channels[idx].publish_rx(true);
        }
        CHANNEL_SYNC_UPP => {}
        _ => err = d::EINVAL_,
    }

    let ch = &mut st.channels[idx];
    if ch.upp {
        if (flags & CHANNEL_SYNCF_FREE) != 0 {
            let fe = ch.sync_upp_free();
            if err == 0 {
                err = fe;
            }
        }
        if (flags & (CHANNEL_SYNCF_ALLOC | CHANNEL_SYNCF_LARGE_ALLOC)) != 0 {
            let ae = ch.sync_upp_alloc((flags & CHANNEL_SYNCF_PURGE) != 0);
            if err == 0 {
                err = ae;
            }
        }
    }

    Some(if err != 0 { Sys::fail(err) } else { Sys::ok(0) })
}

/// Handles `__channel_get_opt` (513) for user-pipe channels. Returns `None` if `fd` is not a user-pipe channel.
pub fn try_channel_get_opt(a: &[u64]) -> Option<Sys> {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return None;
    }
    let fd = a[0] as c_int;
    let opt = a[1] as u32;
    let val_ptr = a[2];
    let len_ptr = a[3];

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &*NX_STATE.get() };
    let ch = st.channels.iter().find(|c| c.chan_fd == fd)?;

    if !valid_guest_range(len_ptr, size_of::<u32>() as u64) {
        return Some(Sys::fail(d::EINVAL_));
    }
    let thresh = match opt {
        CHOPT_TX_LOWAT_THRESH => ch.cinfo.cinfo_tx_lowat,
        CHOPT_RX_LOWAT_THRESH => ch.cinfo.cinfo_rx_lowat,
        _ => return Some(Sys::fail(d::ENOPROTOOPT_)),
    };
    let need = size_of::<ChEvThresh>() as u32;
    // SAFETY: valid_guest_range verified len_ptr; val_ptr checked below when non-null.
    unsafe {
        if val_ptr != 0 {
            let cap = ptr::read_unaligned(len_ptr as usize as *const u32);
            if cap < need || !valid_guest_range(val_ptr, u64::from(need)) {
                return Some(Sys::fail(d::EINVAL_));
            }
            ptr::write_unaligned(val_ptr as usize as *mut ChEvThresh, thresh);
        }
        ptr::write_unaligned(len_ptr as usize as *mut u32, need);
    }
    Some(Sys::ok(0))
}

/// Handles `__channel_set_opt` (514) for user-pipe channels. Returns `None` if `fd` is not a user-pipe channel.
pub fn try_channel_set_opt(a: &[u64]) -> Option<Sys> {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return None;
    }
    let fd = a[0] as c_int;
    let opt = a[1] as u32;
    let val_ptr = a[2];
    let val_len = a[3] as u32;

    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK.
    let st = unsafe { &mut *NX_STATE.get() };
    let ch = st.channels.iter_mut().find(|c| c.chan_fd == fd)?;

    match opt {
        CHOPT_TX_LOWAT_THRESH | CHOPT_RX_LOWAT_THRESH => {
            if (val_len as usize) < size_of::<ChEvThresh>()
                || !valid_guest_range(val_ptr, size_of::<ChEvThresh>() as u64)
            {
                return Some(Sys::fail(d::EINVAL_));
            }
            // SAFETY: valid_guest_range verified ChEvThresh readable bytes.
            let thresh = unsafe { ptr::read_unaligned(val_ptr as usize as *const ChEvThresh) };
            if opt == CHOPT_TX_LOWAT_THRESH {
                ch.cinfo.cinfo_tx_lowat = thresh;
            } else {
                ch.cinfo.cinfo_rx_lowat = thresh;
            }
            Some(Sys::ok(0))
        }
        CHOPT_IF_ADV_CONF => Some(Sys::ok(0)),
        _ => Some(Sys::fail(d::ENOPROTOOPT_)),
    }
}

/// Clears a level-triggered RX notification once the guest has consumed all slots from the mapped RX ring.
pub fn consumed_rx_notification(fd: c_int) -> bool {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let _hold = lock_state();
    // SAFETY: guarded by NX_LOCK so channel and ring mapping stay live.
    let st = unsafe { &*NX_STATE.get() };
    let Some(ch) = st.channels.iter().find(|c| c.chan_fd == fd) else {
        return false;
    };
    if ch.defunct || !ch.rx_queue.is_empty() || !ch.all_rx_drained() {
        return false;
    }
    ch.clear_rx();
    true
}

/// Validates the guard ID passed to `guarded_close_np(fd, &guard)` for nexus controller and user-pipe
/// channel fds. Returns `0` if `fd` is not managed by `skywalk_nexus` or if the guard matches;
/// returns `EFAULT_` / `EPERM_` on invalid/mismatched guard.
pub fn check_guarded_close(fd: c_int, guard_ptr: u64) -> c_int {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let expected = {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &*NX_STATE.get() };
        if let Some(ctl) = st.controllers.iter().find(|c| c.fd == fd) {
            Some(ctl.guard)
        } else {
            st.channels.iter().find(|c| c.chan_fd == fd).map(|c| c.guard)
        }
    };
    let Some(expected_guard) = expected else {
        return 0;
    };
    if guard_ptr == 0 || !valid_guest_range(guard_ptr, size_of::<u64>() as u64) {
        return d::EFAULT_;
    }
    // SAFETY: valid_guest_range verified 8 readable bytes.
    let provided = unsafe { ptr::read_unaligned(guard_ptr as usize as *const u64) };
    if provided != expected_guard {
        return d::EPERM_;
    }
    0
}

/// Cleans up a nexus controller fd or user-pipe channel fd on `close` / `guarded_close_np`.
pub fn close_fd(fd: c_int) {
    if NX_ACTIVE_FDS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut unmap: Option<(u64, u64)> = None;
    {
        let _hold = lock_state();
        // SAFETY: guarded by NX_LOCK.
        let st = unsafe { &mut *NX_STATE.get() };

        if let Some(pos) = st.controllers.iter().position(|c| c.fd == fd) {
            st.controllers.swap_remove(pos);
            st.providers.retain(|p| p.ctl_fd != fd);
            let mut removed_nexuses = Vec::new();
            st.nexuses.retain(|nx| {
                if nx.ctl_fd == fd {
                    removed_nexuses.push(nx.uuid);
                    false
                } else {
                    true
                }
            });
            for nx_uuid in &removed_nexuses {
                mark_nexus_channels_defunct(st, nx_uuid);
            }
            NX_ACTIVE_FDS.store(st.active_fd_count(), Ordering::Release);
        } else if let Some(pos) = st.channels.iter().position(|c| c.chan_fd == fd) {
            let mut ch = st.channels.swap_remove(pos);
            let nx_uuid = ch.nx_uuid;
            let reject_on_close =
                st.nexuses.iter().find(|nx| nx.uuid == nx_uuid).is_some_and(|nx| nx.params.nxp_reject_on_close != 0);
            ch.mark_defunct();
            unmap = Some(ch.take_mapping());
            if reject_on_close {
                mark_nexus_channels_defunct(st, &nx_uuid);
            }
            NX_ACTIVE_FDS.store(st.active_fd_count(), Ordering::Release);
        }
    }

    if let Some((base, size)) = unmap {
        // SAFETY: channel removed from table and no longer reachable.
        unsafe { unmap_skywalk_region(base, size) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bt;

    // Serialize global nexus state across tests.
    static NX_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn cleanup_all_for_test() {
        let mut fds = Vec::new();
        {
            let _hold = lock_state();
            // SAFETY: guarded by NX_LOCK.
            let st = unsafe { &*NX_STATE.get() };
            for c in &st.controllers {
                fds.push(c.fd);
            }
            for ch in &st.channels {
                fds.push(ch.chan_fd);
            }
        }
        for fd in fds {
            close_fd(fd);
            unsafe { libc::close(fd) };
        }
        reset_after_fork();
    }

    fn poll_events(fd: c_int, events: i16, timeout_ms: c_int) -> i16 {
        let mut pfd = libc::pollfd { fd, events, revents: 0 };
        let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if r > 0 {
            pfd.revents
        } else {
            0
        }
    }

    fn make_reg(name: &[u8], nx_type: u32, req: u32) -> NxprovReg {
        let mut reg: NxprovReg = unsafe { zeroed() };
        reg.nxpreg_version = NXPROV_REG_CURRENT_VERSION;
        reg.nxpreg_requested = req;
        let n = name.len().min(63);
        reg.nxpreg_params.nxp_name[..n].copy_from_slice(&name[..n]);
        reg.nxpreg_params.nxp_namelen = n as u32;
        reg.nxpreg_params.nxp_type = nx_type;
        reg
    }

    fn open_ctl() -> (c_int, u64) {
        let mut init = NxctlInit { ni_version: NEXUSCTL_INIT_CURRENT_VERSION, __ni_align: 0, ni_guard: 0 };
        let r = nexus_open(&[ptr::from_mut(&mut init) as u64, size_of::<NxctlInit>() as u64]);
        assert_eq!(r.err, 0);
        let fd = r.v0 as c_int;
        assert!(fd >= 0);
        assert_ne!(init.ni_guard, 0);
        (fd, init.ni_guard)
    }

    fn send_packet_slot(cinfo: &ChInfo, payload: &[u8], upp: bool) {
        unsafe {
            let base = cinfo.cinfo_mem_base;
            let schema = &*(base as usize as *const UserChannelSchemaHdr);
            assert_eq!(schema.csm_ver, CSM_CURRENT_VERSION);
            assert_ne!(schema.csm_flags & CSM_ACTIVE, 0);
            assert_eq!(schema.csm_md_redzone_cookie, SK_MD_REDZONE_COOKIE);

            let ring_ofs = (base + size_of::<UserChannelSchemaHdr>() as u64) as usize as *const RingOfs;
            let tx_ofs = *ring_ofs.add(0);
            let tx_ring = &mut *((base + tx_ofs.ring_off) as usize as *mut UserChannelRing);
            let tx_sd_base = (base + tx_ofs.sd_off) as usize as *mut UserSlotDesc;
            let md_base = (tx_ring as *const UserChannelRing as u64) + tx_ring.ring_md_base;
            let buf_base = (tx_ring as *const UserChannelRing as u64) + tx_ring.ring_def_buf_base;

            let slot = tx_ring.ring_head;
            assert_ne!(slot, tx_ring.ring_tail, "TX ring must have free space");
            let sd = &mut *tx_sd_base.add(slot as usize);

            let midx = if upp {
                let alloc_ofs = *ring_ofs.add(2);
                let alloc_ring = &mut *((base + alloc_ofs.ring_off) as usize as *mut UserChannelRing);
                let alloc_sd_base = (base + alloc_ofs.sd_off) as usize as *mut UserSlotDesc;
                let aidx = alloc_ring.ring_head;
                assert_ne!(aidx, alloc_ring.ring_tail, "alloc ring must have free packet");
                let asd = &mut *alloc_sd_base.add(aidx as usize);
                assert_ne!(asd.sd_flags & SD_IDX_VALID, 0);
                let m = asd.sd_md_idx;
                asd.sd_md_idx = OBJ_IDX_NONE;
                asd.sd_flags &= !SD_IDX_VALID;
                alloc_ring.ring_head = (aidx + 1) % alloc_ring.ring_num_slots;
                sd.sd_md_idx = m;
                sd.sd_flags |= SD_IDX_VALID;
                m
            } else {
                assert_ne!(sd.sd_flags & SD_IDX_VALID, 0);
                sd.sd_md_idx
            };

            let md_ptr = (md_base + u64::from(midx) * u64::from(tx_ring.ring_md_size) + 16) as usize as *mut UserPacket;
            let pre = &*((md_ptr as usize - 16) as *const MetadataPreamble);
            assert_eq!(pre.mdp_redzone, ((md_ptr as u64) - md_base) ^ SK_MD_REDZONE_COOKIE);

            let pkt = &mut *md_ptr;
            let bidx = pkt.pkt_qum.qum_buf.bidx;
            let bptr = (buf_base + u64::from(bidx) * u64::from(tx_ring.ring_def_buf_size)) as usize as *mut u8;
            ptr::copy_nonoverlapping(payload.as_ptr(), bptr, payload.len());
            pkt.pkt_qum.qum_len = payload.len() as u32;
            pkt.pkt_qum.qum_qflags = QUM_F_FINALIZED;
            pkt.pkt_qum.qum_buf.doff = 0;
            pkt.pkt_qum.qum_buf.dlen = payload.len() as u32;
            sd.sd_len = payload.len() as u16;
            tx_ring.ring_head = (slot + 1) % tx_ring.ring_num_slots;
        }
    }

    fn recv_packet_slot(cinfo: &ChInfo, upp: bool) -> Vec<u8> {
        unsafe {
            let base = cinfo.cinfo_mem_base;
            let ring_ofs = (base + size_of::<UserChannelSchemaHdr>() as u64) as usize as *const RingOfs;
            let rx_ofs = *ring_ofs.add(1);
            let rx_ring = &mut *((base + rx_ofs.ring_off) as usize as *mut UserChannelRing);
            let rx_sd_base = (base + rx_ofs.sd_off) as usize as *mut UserSlotDesc;
            let md_base = (rx_ring as *const UserChannelRing as u64) + rx_ring.ring_md_base;
            let buf_base = (rx_ring as *const UserChannelRing as u64) + rx_ring.ring_def_buf_base;

            let slot = rx_ring.ring_head;
            assert_ne!(slot, rx_ring.ring_tail, "RX ring must contain a packet");
            let sd = &mut *rx_sd_base.add(slot as usize);
            assert_ne!(sd.sd_flags & SD_IDX_VALID, 0);
            let midx = sd.sd_md_idx;
            let md_ptr =
                (md_base + u64::from(midx) * u64::from(rx_ring.ring_md_size) + 16) as usize as *const UserPacket;
            let pre = &*((md_ptr as usize - 16) as *const MetadataPreamble);
            assert_eq!(pre.mdp_redzone, ((md_ptr as u64) - md_base) ^ SK_MD_REDZONE_COOKIE);

            let pkt = &*md_ptr;
            let bidx = pkt.pkt_qum.qum_buf.bidx;
            let doff = pkt.pkt_qum.qum_buf.doff as usize;
            let dlen = pkt.pkt_qum.qum_buf.dlen as usize;
            let bptr = (buf_base + u64::from(bidx) * u64::from(rx_ring.ring_def_buf_size)) as usize as *const u8;
            let data = core::slice::from_raw_parts(bptr.add(doff), dlen).to_vec();

            if upp {
                // Return consumed packet through the UPP free ring just like libsystem_kernel.
                let free_ofs = *ring_ofs.add(3);
                let free_ring = &mut *((base + free_ofs.ring_off) as usize as *mut UserChannelRing);
                let free_sd_base = (base + free_ofs.sd_off) as usize as *mut UserSlotDesc;
                let fidx = free_ring.ring_head;
                let fsd = &mut *free_sd_base.add(fidx as usize);
                fsd.sd_md_idx = midx;
                fsd.sd_flags = SD_IDX_VALID;
                free_ring.ring_head = (fidx + 1) % free_ring.ring_num_slots;
                sd.sd_md_idx = OBJ_IDX_NONE;
                sd.sd_flags &= !SD_IDX_VALID;
            }
            rx_ring.ring_head = (slot + 1) % rx_ring.ring_num_slots;
            data
        }
    }

    #[test]
    fn nexus_abi_sizes_and_offsets_match_xnu_12377() {
        assert_eq!(d::B___nexus_open, 503);
        assert_eq!(d::B___nexus_register, 504);
        assert_eq!(d::B___nexus_deregister, 505);
        assert_eq!(d::B___nexus_create, 506);
        assert_eq!(d::B___nexus_destroy, 507);
        assert_eq!(d::B___nexus_get_opt, 508);
        assert_eq!(d::B___nexus_set_opt, 509);

        assert_eq!(size_of::<NxctlInit>(), 16);
        assert_eq!(offset_of!(NxctlInit, ni_guard), 8);
        assert_eq!(size_of::<NxprovReg>(), 256);
        assert_eq!(offset_of!(NxprovReg, nxpreg_params), 64);
        assert_eq!(size_of::<NxprovRegEnt>(), 256);
        assert_eq!(offset_of!(NxprovRegEnt, npre_prov_params), 64);
        assert_eq!(size_of::<NxprovListReq>(), 16);
        assert_eq!(offset_of!(NxprovListReq, nrl_regs), 8);
        assert_eq!(size_of::<NxListReq>(), 32);
        assert_eq!(offset_of!(NxListReq, nl_nx_uuids), 24);
        assert_eq!(size_of::<NxBindReq>(), 56);
        assert_eq!(offset_of!(NxBindReq, nb_port), 16);
        assert_eq!(offset_of!(NxBindReq, nb_flags), 20);
        assert_eq!(offset_of!(NxBindReq, nb_exec_uuid), 24);
        assert_eq!(offset_of!(NxBindReq, nb_key), 40);
        assert_eq!(offset_of!(NxBindReq, nb_key_len), 48);
        assert_eq!(offset_of!(NxBindReq, nb_pid), 52);
        assert_eq!(size_of::<NxUnbindReq>(), 18);
        assert_eq!(offset_of!(NxUnbindReq, nu_port), 16);
        assert_eq!(size_of::<ChListReq>(), 32);
        assert_eq!(offset_of!(ChListReq, cl_ch_uuids), 24);
        assert_eq!(size_of::<NxCfgReq>(), 32);
        assert_eq!(offset_of!(NxCfgReq, nc_req), 24);
    }

    fn run_full_user_pipe_lifecycle(upp: bool) {
        let _guard = NX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cleanup_all_for_test();

        // 1. __nexus_open
        let (ctl_fd, ctl_guard) = open_ctl();

        // 2. __nexus_register (named USER_PIPE provider with custom slots & buf size)
        let mut req_bits = NXPREQ_TX_SLOTS | NXPREQ_RX_SLOTS | NXPREQ_BUF_SIZE;
        if upp {
            req_bits |= NXPREQ_USER_PACKET_POOL;
        }
        let mut reg = make_reg(b"com.apple.bluetooth.airpods.pipe", NEXUS_TYPE_USER_PIPE, req_bits);
        reg.nxpreg_params.nxp_tx_slots = 16;
        reg.nxpreg_params.nxp_rx_slots = 16;
        reg.nxpreg_params.nxp_buf_size = 1024;
        if upp {
            reg.nxpreg_params.nxp_capabilities = NXPCAP_USER_PACKET_POOL;
        }
        let mut prov_uuid = [0u8; 16];
        let r = nexus_register(&[
            ctl_fd as u64,
            ptr::from_ref(&reg) as u64,
            size_of::<NxprovReg>() as u64,
            ptr::from_mut(&mut prov_uuid) as u64,
            16,
        ]);
        assert_eq!(r.err, 0);
        assert_ne!(prov_uuid, [0u8; 16]);

        // 3. __nexus_get_opt(NXOPT_NEXUS_PROV_ENTRY & NXOPT_NEXUS_PROV_LIST)
        let mut nre: NxprovRegEnt = unsafe { zeroed() };
        nre.npre_prov_uuid = prov_uuid;
        let mut nre_len = size_of::<NxprovRegEnt>() as u32;
        let r = nexus_get_opt(&[
            ctl_fd as u64,
            u64::from(NXOPT_NEXUS_PROV_ENTRY),
            ptr::from_mut(&mut nre) as u64,
            ptr::from_mut(&mut nre_len) as u64,
        ]);
        assert_eq!(r.err, 0);
        assert_eq!(nre_len as usize, size_of::<NxprovRegEnt>());
        assert_eq!(nre.npre_prov_params.nxp_type, NEXUS_TYPE_USER_PIPE);
        assert_eq!(nre.npre_prov_params.nxp_tx_rings, 1);
        assert_eq!(nre.npre_prov_params.nxp_rx_rings, 1);
        assert_eq!(nre.npre_prov_params.nxp_tx_slots, 16);
        assert_eq!(nre.npre_prov_params.nxp_rx_slots, 16);
        assert_eq!(nre.npre_prov_params.nxp_buf_size, 1024);
        assert_eq!(nre.npre_prov_params.nxp_meta_size, u32::from(SK_MD_OBJ_SIZE));
        assert_ne!(nre.npre_prov_params.nxp_flags & NXPF_USER_CHANNEL, 0);

        let mut list_buf: [NxprovRegEnt; 4] = unsafe { zeroed() };
        let mut plist = NxprovListReq { nrl_num_regs: 4, __nrl_align: 0, nrl_regs: list_buf.as_mut_ptr() as u64 };
        let mut plist_len = size_of::<NxprovListReq>() as u32;
        assert_eq!(
            nexus_get_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_PROV_LIST),
                ptr::from_mut(&mut plist) as u64,
                ptr::from_mut(&mut plist_len) as u64,
            ])
            .err,
            0
        );
        assert_eq!(plist.nrl_num_regs, 1);
        assert_eq!(list_buf[0].npre_prov_uuid, prov_uuid);

        // 4. __nexus_create + NXOPT_NEXUS_LIST
        let mut nx_uuid = [0u8; 16];
        assert_eq!(
            nexus_create(&[
                ctl_fd as u64,
                ptr::from_ref(&prov_uuid) as u64,
                16,
                ptr::from_mut(&mut nx_uuid) as u64,
                16,
            ])
            .err,
            0
        );
        assert_ne!(nx_uuid, [0u8; 16]);

        let mut nx_buf = [[0u8; 16]; 4];
        let mut nlist = NxListReq {
            nl_prov_uuid: prov_uuid,
            nl_num_nx_uuids: 4,
            __nl_align: 0,
            nl_nx_uuids: nx_buf.as_mut_ptr() as u64,
        };
        let mut nlist_len = size_of::<NxListReq>() as u32;
        assert_eq!(
            nexus_get_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_LIST),
                ptr::from_mut(&mut nlist) as u64,
                ptr::from_mut(&mut nlist_len) as u64,
            ])
            .err,
            0
        );
        assert_eq!(nlist.nl_num_nx_uuids, 1);
        assert_eq!(nx_buf[0], nx_uuid);

        // 5. __nexus_set_opt(NXOPT_NEXUS_BIND): bind client port (0) with key + pid, and server port via NEXUS_PORT_ANY.
        let key_bytes = b"airpods-audio-key-01";
        let my_pid = current_darwin_pid();
        let mut bind_cli = NxBindReq {
            nb_nx_uuid: nx_uuid,
            nb_port: NEXUS_PORT_USER_PIPE_CLIENT,
            nb_flags: NBR_MATCH_PID | NBR_MATCH_KEY,
            nb_exec_uuid: [0; 16],
            nb_key: key_bytes.as_ptr() as u64,
            nb_key_len: key_bytes.len() as u32,
            nb_pid: my_pid,
        };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_mut(&mut bind_cli) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            0
        );

        let mut bind_srv = NxBindReq {
            nb_nx_uuid: nx_uuid,
            nb_port: NEXUS_PORT_ANY,
            nb_flags: NBR_MATCH_PID,
            nb_exec_uuid: [0; 16],
            nb_key: 0,
            nb_key_len: 0,
            nb_pid: my_pid,
        };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_mut(&mut bind_srv) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            0
        );
        assert_eq!(bind_srv.nb_port, NEXUS_PORT_USER_PIPE_SERVER);

        // 6. __channel_open on both ports through `bt::channel_open`
        let ch_mode = if upp { CHMODE_USER_PACKET_POOL } else { 0 };
        let mut cli_init: ChInit = unsafe { zeroed() };
        cli_init.ci_version = bt::CHANNEL_INIT_CURRENT_VERSION;
        cli_init.ci_ch_mode = ch_mode;
        cli_init.ci_ch_ring_id = CHANNEL_RING_ID_ANY;
        cli_init.ci_nx_port = NEXUS_PORT_USER_PIPE_CLIENT;
        cli_init.ci_nx_uuid = nx_uuid;
        cli_init.ci_key = key_bytes.as_ptr() as u64;
        cli_init.ci_key_len = key_bytes.len() as u32;
        let cli_res = bt::channel_open(&[ptr::from_mut(&mut cli_init) as u64, size_of::<ChInit>() as u64]);
        assert_eq!(cli_res.err, 0);
        let cli_fd = cli_res.v0 as c_int;
        assert!(cli_fd >= 0);
        assert_ne!(cli_init.ci_guard, 0);

        let mut srv_init: ChInit = unsafe { zeroed() };
        srv_init.ci_version = bt::CHANNEL_INIT_CURRENT_VERSION;
        srv_init.ci_ch_mode = ch_mode;
        srv_init.ci_ch_ring_id = CHANNEL_RING_ID_ANY;
        srv_init.ci_nx_port = NEXUS_PORT_USER_PIPE_SERVER;
        srv_init.ci_nx_uuid = nx_uuid;
        let srv_res = bt::channel_open(&[ptr::from_mut(&mut srv_init) as u64, size_of::<ChInit>() as u64]);
        assert_eq!(srv_res.err, 0);
        let srv_fd = srv_res.v0 as c_int;
        assert!(srv_fd >= 0);
        assert_ne!(srv_init.ci_guard, 0);

        // Verify NXOPT_CHANNEL_LIST sees both channels.
        let mut ch_uuids = [[0u8; 16]; 4];
        let mut clist = ChListReq {
            cl_nx_uuid: nx_uuid,
            cl_num_ch_uuids: 4,
            __cl_align: 0,
            cl_ch_uuids: ch_uuids.as_mut_ptr() as u64,
        };
        let mut clist_len = size_of::<ChListReq>() as u32;
        assert_eq!(
            nexus_get_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_CHANNEL_LIST),
                ptr::from_mut(&mut clist) as u64,
                ptr::from_mut(&mut clist_len) as u64,
            ])
            .err,
            0
        );
        assert_eq!(clist.cl_num_ch_uuids, 2);

        // 7. __channel_get_info + __channel_set_opt / __channel_get_opt
        let mut cli_info: ChInfo = unsafe { zeroed() };
        let mut srv_info: ChInfo = unsafe { zeroed() };
        assert_eq!(
            bt::channel_get_info(&[cli_fd as u64, ptr::from_mut(&mut cli_info) as u64, size_of::<ChInfo>() as u64]).err,
            0
        );
        assert_eq!(
            bt::channel_get_info(&[srv_fd as u64, ptr::from_mut(&mut srv_info) as u64, size_of::<ChInfo>() as u64]).err,
            0
        );
        assert_eq!(cli_info.cinfo_nx_port, NEXUS_PORT_USER_PIPE_CLIENT);
        assert_eq!(srv_info.cinfo_nx_port, NEXUS_PORT_USER_PIPE_SERVER);
        assert_ne!(cli_info.cinfo_mem_base, 0);
        assert_ne!(srv_info.cinfo_mem_base, 0);

        let lowat = ChEvThresh { cet_unit: 1, cet_value: 4 };
        assert_eq!(
            bt::channel_set_opt(&[
                cli_fd as u64,
                u64::from(CHOPT_RX_LOWAT_THRESH),
                ptr::from_ref(&lowat) as u64,
                size_of::<ChEvThresh>() as u64,
            ])
            .err,
            0
        );
        let mut got_lowat = ChEvThresh::default();
        let mut got_len = size_of::<ChEvThresh>() as u32;
        assert_eq!(
            bt::channel_get_opt(&[
                cli_fd as u64,
                u64::from(CHOPT_RX_LOWAT_THRESH),
                ptr::from_mut(&mut got_lowat) as u64,
                ptr::from_mut(&mut got_len) as u64,
            ])
            .err,
            0
        );
        assert_eq!(got_lowat, lowat);

        // 8. Bidirectional packet transfer across the user-pipe!
        let sync_flags = if upp { CHANNEL_SYNCF_ALLOC | CHANNEL_SYNCF_FREE } else { 0 };
        let msg_c2s = b"AirPods-LEA-Control-Frame-ClientToServer";
        send_packet_slot(&cli_info, msg_c2s, upp);
        assert_eq!(bt::channel_sync(&[cli_fd as u64, u64::from(CHANNEL_SYNC_TX), u64::from(sync_flags)]).err, 0);

        // Server fd must be immediately POLLIN-ready!
        assert_ne!(poll_events(srv_fd, libc::POLLIN, 100) & libc::POLLIN, 0);
        assert_eq!(bt::channel_sync(&[srv_fd as u64, u64::from(CHANNEL_SYNC_RX), u64::from(sync_flags)]).err, 0);
        assert_eq!(recv_packet_slot(&srv_info, upp), msg_c2s);
        assert_eq!(bt::channel_sync(&[srv_fd as u64, u64::from(CHANNEL_SYNC_RX), u64::from(sync_flags)]).err, 0);

        // Server -> Client reply
        let msg_s2c = b"AirPods-LEA-ACK-ServerToClient";
        send_packet_slot(&srv_info, msg_s2c, upp);
        assert_eq!(bt::channel_sync(&[srv_fd as u64, u64::from(CHANNEL_SYNC_TX), u64::from(sync_flags)]).err, 0);
        assert_ne!(poll_events(cli_fd, libc::POLLIN, 100) & libc::POLLIN, 0);
        assert_eq!(recv_packet_slot(&cli_info, upp), msg_s2c);
        // Also verify consumed_rx_notification clears level notification when head == tail.
        assert!(bt::consumed_rx_notification(cli_fd));
        assert_eq!(poll_events(cli_fd, libc::POLLIN, 0) & libc::POLLIN, 0);

        // 9. Unbind, destroy nexus, deregister provider, close channels & controller via guarded_close_np check
        let unbind_cli = NxUnbindReq { nu_nx_uuid: nx_uuid, nu_port: NEXUS_PORT_USER_PIPE_CLIENT };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_UNBIND),
                ptr::from_ref(&unbind_cli) as u64,
                size_of::<NxUnbindReq>() as u64,
            ])
            .err,
            0
        );
        assert_eq!(nexus_destroy(&[ctl_fd as u64, ptr::from_ref(&nx_uuid) as u64, 16]).err, 0);

        // Destroying nexus marks open channels defunct (CSM_ACTIVE cleared & POLLHUP delivered).
        unsafe {
            let cli_schema = &*(cli_info.cinfo_mem_base as usize as *const UserChannelSchemaHdr);
            assert_eq!(cli_schema.csm_flags & CSM_ACTIVE, 0);
        }
        assert_ne!(poll_events(cli_fd, libc::POLLIN | libc::POLLHUP, 100) & (libc::POLLHUP | libc::POLLIN), 0);

        assert_eq!(nexus_deregister(&[ctl_fd as u64, ptr::from_ref(&prov_uuid) as u64, 16]).err, 0);

        // Guarded close rejects bad guard and accepts exact guard.
        let wrong_guard = ctl_guard ^ 0xff;
        assert_eq!(check_guarded_close(ctl_fd, ptr::from_ref(&wrong_guard) as u64), d::EPERM_);
        assert_eq!(check_guarded_close(ctl_fd, 0), d::EFAULT_);
        assert_eq!(check_guarded_close(ctl_fd, ptr::from_ref(&ctl_guard) as u64), 0);

        assert_eq!(check_guarded_close(cli_fd, ptr::from_ref(&cli_init.ci_guard) as u64), 0);
        assert_eq!(check_guarded_close(srv_fd, ptr::from_ref(&srv_init.ci_guard) as u64), 0);

        bt::close_fd(cli_fd);
        bt::close_fd(srv_fd);
        bt::close_fd(ctl_fd);
        unsafe {
            libc::close(cli_fd);
            libc::close(srv_fd);
            libc::close(ctl_fd);
        }
        assert_eq!(NX_ACTIVE_FDS.load(Ordering::Acquire), 0);
    }

    #[test]
    fn user_pipe_full_lifecycle_slot_mode() {
        run_full_user_pipe_lifecycle(false);
    }

    #[test]
    fn user_pipe_full_lifecycle_upp_mode() {
        run_full_user_pipe_lifecycle(true);
    }

    #[test]
    fn user_pipe_anonymous_pending_delivery_and_reject_on_close() {
        let _guard = NX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cleanup_all_for_test();

        let (ctl_fd, _) = open_ctl();
        let mut reg = make_reg(
            b"com.apple.upipe.anon",
            NEXUS_TYPE_USER_PIPE,
            NXPREQ_ANONYMOUS | NXPREQ_REJECT_ON_CLOSE | NXPREQ_TX_SLOTS | NXPREQ_RX_SLOTS,
        );
        reg.nxpreg_params.nxp_flags = NXPF_ANONYMOUS;
        reg.nxpreg_params.nxp_reject_on_close = 1;
        reg.nxpreg_params.nxp_tx_slots = 8;
        reg.nxpreg_params.nxp_rx_slots = 8;
        let mut prov_uuid = [0u8; 16];
        assert_eq!(
            nexus_register(&[
                ctl_fd as u64,
                ptr::from_ref(&reg) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            0
        );
        let mut nx_uuid = [0u8; 16];
        assert_eq!(
            nexus_create(&[
                ctl_fd as u64,
                ptr::from_ref(&prov_uuid) as u64,
                16,
                ptr::from_mut(&mut nx_uuid) as u64,
                16,
            ])
            .err,
            0
        );

        // Binding an anonymous nexus fails with ENXIO (XNU behavior).
        let bind = NxBindReq {
            nb_nx_uuid: nx_uuid,
            nb_port: 0,
            nb_flags: NBR_MATCH_PID,
            nb_exec_uuid: [0; 16],
            nb_key: 0,
            nb_key_len: 0,
            nb_pid: current_darwin_pid(),
        };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_ref(&bind) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            d::ENXIO_
        );

        // Open server port BEFORE client port and send a packet: drains cleanly and buffers for peer.
        let mut srv_init: ChInit = unsafe { zeroed() };
        srv_init.ci_version = bt::CHANNEL_INIT_CURRENT_VERSION;
        srv_init.ci_ch_ring_id = CHANNEL_RING_ID_ANY;
        srv_init.ci_nx_port = NEXUS_PORT_USER_PIPE_SERVER;
        srv_init.ci_nx_uuid = nx_uuid;
        let srv_fd = bt::channel_open(&[ptr::from_mut(&mut srv_init) as u64, size_of::<ChInit>() as u64]).v0 as c_int;
        let mut srv_info: ChInfo = unsafe { zeroed() };
        assert_eq!(
            bt::channel_get_info(&[srv_fd as u64, ptr::from_mut(&mut srv_info) as u64, size_of::<ChInfo>() as u64]).err,
            0
        );

        send_packet_slot(&srv_info, b"early-packet", false);
        assert_eq!(bt::channel_sync(&[srv_fd as u64, u64::from(CHANNEL_SYNC_TX), 0]).err, 0);

        // Client opens later and receives the buffered packet immediately.
        let mut cli_init: ChInit = unsafe { zeroed() };
        cli_init.ci_version = bt::CHANNEL_INIT_CURRENT_VERSION;
        cli_init.ci_ch_ring_id = CHANNEL_RING_ID_ANY;
        cli_init.ci_nx_port = NEXUS_PORT_USER_PIPE_CLIENT;
        cli_init.ci_nx_uuid = nx_uuid;
        let cli_fd = bt::channel_open(&[ptr::from_mut(&mut cli_init) as u64, size_of::<ChInit>() as u64]).v0 as c_int;
        let mut cli_info: ChInfo = unsafe { zeroed() };
        assert_eq!(
            bt::channel_get_info(&[cli_fd as u64, ptr::from_mut(&mut cli_info) as u64, size_of::<ChInfo>() as u64]).err,
            0
        );
        assert_ne!(poll_events(cli_fd, libc::POLLIN, 100) & libc::POLLIN, 0);
        assert_eq!(recv_packet_slot(&cli_info, false), b"early-packet");

        // Closing server triggers reject_on_close -> client becomes defunct and TX sync returns ENXIO.
        bt::close_fd(srv_fd);
        unsafe { libc::close(srv_fd) };
        assert_eq!(bt::channel_sync(&[cli_fd as u64, u64::from(CHANNEL_SYNC_TX), 0]).err, d::ENXIO_);

        bt::close_fd(cli_fd);
        bt::close_fd(ctl_fd);
        unsafe {
            libc::close(cli_fd);
            libc::close(ctl_fd);
        }
    }

    #[test]
    fn nexus_validation_and_error_cases() {
        let _guard = NX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cleanup_all_for_test();

        // Bad __nexus_open arguments.
        assert_eq!(nexus_open(&[0, size_of::<NxctlInit>() as u64]).err, d::EINVAL_);
        let mut bad_init = NxctlInit { ni_version: 99, __ni_align: 0, ni_guard: 0 };
        assert_eq!(nexus_open(&[ptr::from_mut(&mut bad_init) as u64, 4]).err, d::EINVAL_);
        assert_eq!(nexus_open(&[ptr::from_mut(&mut bad_init) as u64, size_of::<NxctlInit>() as u64]).err, d::ENOTSUP_);

        let (ctl_fd, _) = open_ctl();

        // Bad __nexus_register arguments.
        let mut reg = make_reg(b"bad-ver", NEXUS_TYPE_USER_PIPE, 0);
        reg.nxpreg_version = 2;
        let mut prov_uuid = [0u8; 16];
        assert_eq!(
            nexus_register(&[
                ctl_fd as u64,
                ptr::from_ref(&reg) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            d::EINVAL_
        );
        // Empty name rejected.
        let mut reg_empty = make_reg(b"", NEXUS_TYPE_USER_PIPE, 0);
        reg_empty.nxpreg_params.nxp_namelen = 0;
        assert_eq!(
            nexus_register(&[
                ctl_fd as u64,
                ptr::from_ref(&reg_empty) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            d::EINVAL_
        );
        // Kernel-pipe type rejected from userland.
        let reg_kpipe = make_reg(b"kpipe", NEXUS_TYPE_KERNEL_PIPE, 0);
        assert_eq!(
            nexus_register(&[
                ctl_fd as u64,
                ptr::from_ref(&reg_kpipe) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            d::EINVAL_
        );

        // Non-nexus valid fd returns ENODEV, invalid fd returns EBADF.
        let reg_ok = make_reg(b"ok-pipe", NEXUS_TYPE_USER_PIPE, 0);
        assert_eq!(
            nexus_register(&[
                0, // stdin is a valid non-nexus fd
                ptr::from_ref(&reg_ok) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            d::ENODEV_
        );
        assert_eq!(
            nexus_register(&[
                99999,
                ptr::from_ref(&reg_ok) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            d::EBADF_
        );

        // Register valid named provider + create instance.
        assert_eq!(
            nexus_register(&[
                ctl_fd as u64,
                ptr::from_ref(&reg_ok) as u64,
                size_of::<NxprovReg>() as u64,
                ptr::from_mut(&mut prov_uuid) as u64,
                16,
            ])
            .err,
            0
        );
        let unknown_uuid = [0xabu8; 16];
        let mut nx_uuid = [0u8; 16];
        assert_eq!(
            nexus_create(&[
                ctl_fd as u64,
                ptr::from_ref(&unknown_uuid) as u64,
                16,
                ptr::from_mut(&mut nx_uuid) as u64,
                16,
            ])
            .err,
            d::ENOENT_
        );
        assert_eq!(
            nexus_create(&[
                ctl_fd as u64,
                ptr::from_ref(&prov_uuid) as u64,
                16,
                ptr::from_mut(&mut nx_uuid) as u64,
                16,
            ])
            .err,
            0
        );

        // Named provider refuses channel open on unbound port with EACCES.
        let mut ch_init: ChInit = unsafe { zeroed() };
        ch_init.ci_version = bt::CHANNEL_INIT_CURRENT_VERSION;
        ch_init.ci_ch_ring_id = CHANNEL_RING_ID_ANY;
        ch_init.ci_nx_port = NEXUS_PORT_USER_PIPE_CLIENT;
        ch_init.ci_nx_uuid = nx_uuid;
        assert_eq!(bt::channel_open(&[ptr::from_mut(&mut ch_init) as u64, size_of::<ChInit>() as u64]).err, d::EACCES_);

        // Out-of-range port on USER_PIPE fails with EDOM.
        let bad_port_bind = NxBindReq {
            nb_nx_uuid: nx_uuid,
            nb_port: 2,
            nb_flags: NBR_MATCH_PID,
            nb_exec_uuid: [0; 16],
            nb_key: 0,
            nb_key_len: 0,
            nb_pid: current_darwin_pid(),
        };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_ref(&bad_port_bind) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            d::EDOM_
        );

        // Bind with key -> double bind fails EEXIST, wrong key fails EACCES.
        let key = b"secret";
        let bind_ok = NxBindReq {
            nb_nx_uuid: nx_uuid,
            nb_port: 0,
            nb_flags: NBR_MATCH_KEY,
            nb_exec_uuid: [0; 16],
            nb_key: key.as_ptr() as u64,
            nb_key_len: key.len() as u32,
            nb_pid: 0,
        };
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_ref(&bind_ok) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            0
        );
        assert_eq!(
            nexus_set_opt(&[
                ctl_fd as u64,
                u64::from(NXOPT_NEXUS_BIND),
                ptr::from_ref(&bind_ok) as u64,
                size_of::<NxBindReq>() as u64,
            ])
            .err,
            d::EEXIST_
        );
        let wrong_key = b"wrong!";
        ch_init.ci_key = wrong_key.as_ptr() as u64;
        ch_init.ci_key_len = wrong_key.len() as u32;
        assert_eq!(bt::channel_open(&[ptr::from_mut(&mut ch_init) as u64, size_of::<ChInit>() as u64]).err, d::EACCES_);

        // Double destroy returns ENOENT on second call.
        assert_eq!(nexus_destroy(&[ctl_fd as u64, ptr::from_ref(&nx_uuid) as u64, 16]).err, 0);
        assert_eq!(nexus_destroy(&[ctl_fd as u64, ptr::from_ref(&nx_uuid) as u64, 16]).err, d::ENOENT_);

        // Double deregister returns ENOENT on second call.
        assert_eq!(nexus_deregister(&[ctl_fd as u64, ptr::from_ref(&prov_uuid) as u64, 16]).err, 0);
        assert_eq!(nexus_deregister(&[ctl_fd as u64, ptr::from_ref(&prov_uuid) as u64, 16]).err, d::ENOENT_);

        // Stale fd after close returns EBADF.
        bt::close_fd(ctl_fd);
        unsafe { libc::close(ctl_fd) };
        assert_eq!(nexus_deregister(&[ctl_fd as u64, ptr::from_ref(&prov_uuid) as u64, 16]).err, d::EBADF_);
    }

    #[test]
    fn reset_after_fork_clears_inherited_state() {
        let _guard = NX_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cleanup_all_for_test();

        let (ctl_fd, _) = open_ctl();
        assert_eq!(NX_ACTIVE_FDS.load(Ordering::Acquire), 1);
        reset_after_fork();
        assert_eq!(NX_ACTIVE_FDS.load(Ordering::Acquire), 0);
        unsafe { libc::close(ctl_fd) };
    }
}
