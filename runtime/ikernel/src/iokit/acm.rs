// SPDX-License-Identifier: GPL-3.0-or-later
//! Unprivileged contexts for the software phone with no enrolled credentials.
//! The service has no access to host credentials and cannot verify device ownership.

use super::{
    chain, conforms, kIOReturnBadArgument, kIOReturnNoResources, kIOReturnNoSpace, kIOReturnNotFound,
    kIOReturnUnsupported, set_prop, vstr, Node, Reader, ReplySpec,
};

const CLASS: &[u8] = b"AppleCredentialManager";
const LOCAL: &[u8] = b"OneiOSCredentialManager";
const RATCHET_STATE_SIZE: u32 = 0x200;
const UNMET: [u32; 6] = [0, 1, 1, 1, 4, 0];
const DENIED: [u32; 5] = [0, 6, 1, 1, 0];
const NO_REQUIREMENT: [u32; 5] = [1, 6, 2, 1, 0];

pub(super) fn local(node: &Node) -> bool {
    node.cls == CLASS && node.name == LOCAL
}

pub(super) fn handles(node: &Node) -> bool {
    local(node) || node.cls == CLASS
}

pub(super) fn publish(nodes: &mut Vec<Node>) {
    if nodes.iter().any(|n| conforms(n, CLASS)) {
        return;
    }
    let Some(parent) = nodes.iter().position(|n| n.cls == b"IOResources") else { return };
    let Some(id) = nodes.iter().map(|n| n.id).max().and_then(|top| top.checked_add(1)) else { return };
    let mut node = Node {
        name: LOCAL.to_vec(),
        cls: CLASS.to_vec(),
        chain: chain(&[CLASS, b"IOService", b"IORegistryEntry", b"OSObject"]),
        id,
        planes: 1,
        parent: parent as i32,
        ..Default::default()
    };
    set_prop(&mut node.props, b"IOClass", vstr(CLASS));
    set_prop(&mut node.props, b"IOProviderClass", vstr(b"IOResources"));
    set_prop(&mut node.props, b"IOUserClientClass", vstr(b"AppleCredentialManagerUserClient"));
    let index = nodes.len() as i32;
    nodes[parent].children.push(index);
    nodes.push(node);
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], i32> {
    let (value, rest) = bytes.split_at_checked(n).ok_or(kIOReturnBadArgument)?;
    *bytes = rest;
    Ok(value)
}

fn word(bytes: &mut &[u8]) -> Result<usize, i32> {
    Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()) as usize)
}

fn field<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], i32> {
    let len = word(bytes)?;
    take(bytes, len)
}

// A structured requirement is never satisfied here. Distinguish an intact
// envelope from a malformed message without attempting any authentication.
fn complete_set(der: &[u8]) -> bool {
    let [0x31, size, data @ ..] = der else { return false };
    if *size < 128 {
        return data.len() == *size as usize;
    }
    let width = (size & 127) as usize;
    if !(1..=4).contains(&width) || data.len() < width || data[0] == 0 {
        return false;
    }
    let count = data[..width].iter().fold(0usize, |n, b| (n << 8) | *b as usize);
    count >= 128 && data.len() - width == count
}

fn acl(mut body: &[u8], with_operation: bool) -> Result<&'static [u32], i32> {
    take(&mut body, 16)?; // empty context name
    let condition = field(&mut body)?;
    if with_operation {
        field(&mut body)?;
    }
    take(&mut body, 5)?; // preflight and maximum credential age
    let count = word(&mut body)?;
    if count > body.len() / 8 {
        return Err(kIOReturnBadArgument);
    }
    for _ in 0..count {
        word(&mut body)?;
        field(&mut body)?;
    }
    if !body.is_empty() {
        return Err(kIOReturnBadArgument);
    }
    match condition {
        // Only the literal unconditional boolean has no requirement. The
        // guest serializer also uses 01 for true. Never infer it from absence.
        [1, 1, 0xff | 1] => Ok(&NO_REQUIREMENT),
        [1, 1, 0] => Ok(&DENIED),
        der if complete_set(der) => Ok(&UNMET),
        _ => Err(kIOReturnBadArgument),
    }
}

// GetEnvironmentVariable (command 0x19): on macOS, SecurityAgent queries variables 16 and 20
// at login for preboot/SmartCard token credentials; answering them with 4 zero bytes makes
// SecurityAgent treat "" as a paired SmartCard user and poll ctkd for 120 seconds before
// showing the login window. Answering them as absent (kIOReturnNotFound) lets login proceed.
fn absent_env_variable(body: &[u8]) -> bool {
    body.get(..4).is_some_and(|raw| matches!(u32::from_le_bytes(raw.try_into().unwrap()), 16 | 20))
}

// SEPControl (command 0x33): 16-byte context id, parameter count + parameters (type u32,
// length u32, data), then input length + input bytes. For {1, 2, 0} (Stolen Device Protection
// ratchet status), returns kRatchetStateSize (0x200) zero bytes; other valid inputs return 0.
fn sep_control(mut body: &[u8]) -> Result<u32, i32> {
    take(&mut body, 16)?;
    let parameters = word(&mut body)?;
    if parameters > body.len() / 8 {
        return Err(kIOReturnBadArgument);
    }
    for _ in 0..parameters {
        word(&mut body)?;
        field(&mut body)?;
    }
    let input = field(&mut body)?;
    if input.len() == 12 {
        let code = u32::from_le_bytes(input[0..4].try_into().unwrap());
        let operation = u32::from_le_bytes(input[4..8].try_into().unwrap());
        if code == 1 && operation == 2 {
            return Ok(RATCHET_STATE_SIZE);
        }
    }
    Ok(0)
}

// The name of an empty context carries no authentication state. Never retain
// or log request bodies.
fn command(input: &[u8]) -> Result<Vec<u8>, i32> {
    let Some((header, body)) = input.split_at_checked(8) else { return Err(kIOReturnBadArgument) };
    if &header[..4] != b"DRCS" || header[7] != 2 {
        return Err(kIOReturnBadArgument);
    }
    match header[4] {
        0x24 | 0x34 => {
            let mut reply = vec![0; 21];
            // SAFETY: the first 16 bytes of the reply hold a new opaque name.
            if unsafe { libc::getrandom(reply.as_mut_ptr().cast(), 16, 0) } != 16 {
                return Err(kIOReturnNoResources);
            }
            Ok(reply)
        }
        // Delete, add/remove credentials on an empty context, or export its name.
        0x02 | 0x05 | 0x06 | 0x09 | 0x13 if body.len() >= 16 => Ok(Vec::new()),
        0x12 | 0x25 => {
            // An external form imports a name only. It cannot import credentials
            // and is never evidence for a policy or a structured constraint.
            if body.len() != 16 {
                return Err(kIOReturnBadArgument);
            }
            let mut reply = vec![0; if header[4] == 0x25 { 9 } else { 5 }];
            if body.iter().any(|&b| b != 0) {
                reply[0] = 1;
                if header[4] == 0x25 {
                    reply[5] = 1;
                }
            }
            Ok(reply)
        }
        0x19 => {
            if absent_env_variable(body) {
                return Err(kIOReturnNotFound);
            }
            Ok(vec![0; 4])
        }
        0x29 => Ok(vec![0; 4]),
        0x0b | 0x20 => Ok(acl(body, header[4] == 0x20)?.iter().flat_map(|n| n.to_le_bytes()).collect()),
        0x03 => {
            let policy = body.get(16..).ok_or(kIOReturnBadArgument)?;
            let end = policy.iter().position(|&b| b == 0).ok_or(kIOReturnBadArgument)?;
            if !policy[..end].starts_with(b"DeviceOwnerAuthentication") {
                return Err(kIOReturnUnsupported);
            }
            Ok(UNMET.into_iter().flat_map(u32::to_le_bytes).collect())
        }
        0x33 => {
            let length = sep_control(body)?;
            let mut reply = vec![0u8; 4 + length as usize];
            reply[..4].copy_from_slice(&length.to_le_bytes());
            Ok(reply)
        }
        _ => Err(kIOReturnUnsupported),
    }
}

const FIXED: usize = 5 * 4 + 4 * 8;

pub(super) fn call(rd: &Reader, out: &mut ReplySpec) -> Result<(), i32> {
    // Validate a bounded snapshot. The inline request lives in guest memory,
    // and another thread can change or unmap it while we decode the fields.
    let len = rd.left();
    if !(FIXED..=FIXED + 4096).contains(&len) {
        return Err(kIOReturnBadArgument);
    }
    let mut data = vec![0u8; len];
    if !crate::bsd_sysctl::copy_in(data.as_mut_ptr().cast(), rd.p_ as u64, len) {
        return Err(kIOReturnBadArgument);
    }
    respond(&data, out)
}

fn respond(mut data: &[u8], out: &mut ReplySpec) -> Result<(), i32> {
    // Synchronous IOConnect method with an inline request, no scalar inputs
    // and the four address/size words set to zero.
    let selector = word(&mut data)?;
    if word(&mut data)? != 0 {
        return Err(kIOReturnBadArgument);
    }
    let input = field(&mut data)?;
    take(&mut data, input.len().next_multiple_of(4) - input.len())?;
    if take(&mut data, 16)? != [0; 16] {
        return Err(kIOReturnBadArgument);
    }
    let capacity = word(&mut data)?;
    let scalars = word(&mut data)?;
    if data != [0; 16] {
        return Err(kIOReturnBadArgument);
    }
    match selector {
        2 if input.is_empty() && scalars == 1 => out.method_output(&[], &[0], 0),
        0 if scalars == 0 => {
            let reply = command(input)?;
            if reply.len() > capacity {
                return Err(kIOReturnNoSpace);
            }
            out.method_output(&reply, &[], 0);
        }
        _ => return Err(kIOReturnUnsupported),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mig::Request;

    fn request(op: u8) -> Vec<u8> {
        vec![b'D', b'R', b'C', b'S', op, 0, 0, 2]
    }

    fn method(command: &[u8], cap: u32) -> Vec<u8> {
        let mut data = ReplySpec::default();
        data.u32(0);
        data.u32(0);
        data.inband(command);
        data.u64(0);
        data.u64(0);
        data.u32(cap);
        data.u32(0);
        data.u64(0);
        data.u64(0);
        data.payload
    }

    fn invoke(bytes: &[u8]) -> Result<Vec<u8>, i32> {
        let mut out = ReplySpec::default();
        respond(bytes, &mut out)?;
        Ok(out.payload)
    }

    #[test]
    fn software_phone_client_reads_only_a_complete_synchronous_guest_request() {
        use crate::iokit::{
            building_registry, g_conns, serve, tests::REGISTRY_TEST_LOCK, Kobj, ObjectList, Registry, REGISTRY_READY,
        };
        use crate::{bsd_sysctl, ipc, shm, vm};
        use std::sync::atomic::Ordering;

        let _registry = REGISTRY_TEST_LOCK.lock().unwrap();
        let _ipc = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        shm::init();
        ipc::init(1);
        let loaded = REGISTRY_READY.swap(true, Ordering::AcqRel);
        let mut tree = Registry::empty();
        tree.g_nodes.push(Node { cls: b"IOResources".to_vec(), id: 20, ..Default::default() });
        publish(&mut tree.g_nodes);
        let saved = std::mem::replace(building_registry(), tree);
        // SAFETY: the fixture owns the registry and the connection table until restored below.
        let conns = unsafe { g_conns.get().replace(ObjectList::new()) };
        let page = vm::test_guest_page();
        let dispatch = |kind, id, kobj_data, bytes: &[u8]| {
            assert!(bsd_sysctl::copy_out(page, bytes.as_ptr().cast(), bytes.len()));
            let rq =
                Request { id, kobj_data, data: page as *const u8, data_size: bytes.len() as u32, ..Default::default() };
            let mut out = ReplySpec::default();
            assert!(serve(kind, &rq, &mut out));
            out
        };
        assert_eq!(dispatch(Kobj::kIoObject, 2862, 1, &1u32.to_le_bytes()).ret, kIOReturnUnsupported);
        let open = dispatch(Kobj::kIoObject, 2862, 1, &[0; 4]);
        assert_eq!(open.ret, 0);
        let mut slot = 0;
        assert_eq!(ipc::kobject_of(open.ports[0], Some(&mut slot)), Kobj::kIoConnect);
        let input = method(&check(0x20, &[1, 1, 0], b"use"), 20);
        let reply = dispatch(Kobj::kIoConnect, 2865, slot, &input);
        assert_eq!(reply.ret, 0);
        assert_eq!(&reply.payload[..12], &[20, 0, 0, 0, 0, 0, 0, 0, 6, 0, 0, 0]);
        assert_eq!(dispatch(Kobj::kIoConnect, 2866, slot, &input).ret, kIOReturnUnsupported);
        assert_eq!(dispatch(Kobj::kIoConnect, 2865, slot, &input[..input.len() - 1]).ret, kIOReturnBadArgument);
        assert_eq!(dispatch(Kobj::kIoConnect, 2865, slot, &[0; FIXED + 4097]).ret, kIOReturnBadArgument);
        assert_eq!(ipc::port_deallocate(open.ports[0]), 0);
        // SAFETY: this test owns the page and retains both locks.
        unsafe {
            assert_eq!(libc::munmap(page as *mut _, vm::kPage as usize), 0);
            *g_conns.get() = conns;
        }
        *building_registry() = saved;
        REGISTRY_READY.store(loaded, Ordering::Release);
    }

    #[test]
    fn only_publish_under_resources_once_and_preserve_existing_services() {
        let mut nodes = Vec::new();
        publish(&mut nodes);
        assert!(nodes.is_empty());
        nodes.push(Node { cls: b"IOResources".to_vec(), id: 41, ..Default::default() });
        publish(&mut nodes);
        publish(&mut nodes);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].children, [1]);
        assert_eq!(nodes[1].id, 42);
        assert!(local(&nodes[1]));
        nodes[1].name = CLASS.to_vec();
        publish(&mut nodes);
        assert_eq!(nodes.len(), 2);
        assert!(!local(&nodes[1]));
    }

    #[test]
    fn external_forms_only_name_empty_contexts() {
        for (op, len) in [(0x12, 5), (0x25, 9)] {
            let mut input = request(op);
            input.extend_from_slice(&[0; 16]);
            assert_eq!(command(&input), Ok(vec![0; len]));
            input[23] = 42;
            let mut expected = vec![0; len];
            expected[0] = 1;
            if len == 9 {
                expected[5] = 1;
            }
            assert_eq!(command(&input), Ok(expected));
            assert_eq!(invoke(&method(&input, len as u32 - 1)), Err(kIOReturnNoSpace));
            assert_eq!(command(&input[..23]), Err(kIOReturnBadArgument));
            input.push(0);
            assert_eq!(command(&input), Err(kIOReturnBadArgument));
        }
    }

    fn check(op: u8, condition: &[u8], operation: &[u8]) -> Vec<u8> {
        let mut input = request(op);
        input.extend_from_slice(&[4; 16]);
        let mut add = |bytes: &[u8]| {
            input.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            input.extend_from_slice(bytes);
        };
        add(condition);
        if op == 0x20 {
            add(operation);
        }
        input.extend_from_slice(&[0; 5]);
        input.extend_from_slice(&1u32.to_le_bytes());
        input.extend_from_slice(&17u32.to_le_bytes());
        input.extend_from_slice(&2u32.to_le_bytes());
        input.extend_from_slice(&[0, 0]);
        input
    }

    #[test]
    fn only_unconditional_rules_have_no_requirement_with_or_without_operation() {
        for (op, operation) in [(0x0b, b"".as_slice()), (0x20, b""), (0x20, b"use")] {
            for (condition, expected) in [
                (&[1, 1, 0xff][..], &NO_REQUIREMENT[..]),
                (&[1, 1, 1], &NO_REQUIREMENT),
                (&[1, 1, 0], &DENIED),
                (&[0x31, 3, 1, 1, 0xff], &UNMET),
                (&[0x31, 0], &UNMET),
            ] {
                let input = check(op, condition, operation);
                let expected: Vec<_> = expected.iter().flat_map(|n| n.to_le_bytes()).collect();
                assert_eq!(command(&input), Ok(expected.clone()));
                assert_eq!(invoke(&method(&input, expected.len() as u32 - 1)), Err(kIOReturnNoSpace));
                let wire = invoke(&method(&input, 4096)).unwrap();
                assert_eq!(&wire[4..4 + expected.len()], expected);
            }
            let mut long = vec![0x31, 0x81, 0x80];
            long.extend_from_slice(&[0; 128]);
            assert_eq!(acl(&check(op, &long, operation)[8..], op == 0x20), Ok(&UNMET[..]));
        }
    }

    #[test]
    fn malformed_or_incomplete_messages_never_grant_access() {
        for invalid in [
            &[][..],
            &[1, 1, 7],
            &[1, 1, 1, 0],
            &[0x31, 0x80],
            &[0x31, 0x81, 0],
            &[0x31, 0x81, 1, 0],
            &[0x31, 0x82, 0, 0x80],
            &[0x31, 5, 1],
            &[0x31, 0x84, 0xff, 0xff, 0xff, 0xff],
            &[0x31, 0x85],
        ] {
            assert_eq!(command(&check(0x0b, invalid, &[])), Err(kIOReturnBadArgument));
        }
        let mut data = check(0x20, &[1, 1, 0xff], b"use");
        for n in 0..data.len() {
            assert_eq!(command(&data[..n]), Err(kIOReturnBadArgument));
        }
        for i in [24, 31, data.len() - 14, data.len() - 6] {
            let mut broken = data.clone();
            broken[i..i + 4].fill(0xff);
            assert_eq!(command(&broken), Err(kIOReturnBadArgument));
        }
        data.push(0);
        assert_eq!(command(&data), Err(kIOReturnBadArgument));
    }

    #[test]
    fn empty_context_never_authenticates_or_stores_a_credential() {
        let new = request(0x24);
        let body = method(&new, 21);
        let reply = invoke(&body).unwrap();
        assert_eq!(&reply[..4], &21u32.to_le_bytes());
        assert!(reply[4..20].iter().any(|&b| b != 0));
        assert_eq!(&reply[20..25], &[0; 5]);
        for len in 0..body.len() {
            assert!(invoke(&body[..len]).is_err());
        }
        assert_eq!(invoke(&method(&new, 20)), Err(kIOReturnNoSpace));
        let mut check = request(0x03);
        check.extend_from_slice(&reply[4..20]);
        check.extend_from_slice(b"DeviceOwnerAuthenticationWithBiometrics\0");
        let unmet = invoke(&method(&check, 24)).unwrap();
        assert_eq!(&unmet[4..8], &[0; 4]);
        assert_eq!(command(&check[..check.len() - 1]), Err(kIOReturnBadArgument));
        check[4] = 0x05;
        assert_eq!(command(&check), Ok(Vec::new()));
        check[4] = 0x7f;
        assert_eq!(command(&check), Err(kIOReturnUnsupported));
        check[7] = 0;
        assert_eq!(command(&check), Err(kIOReturnBadArgument));
    }

    #[test]
    fn macos_acm_commands_and_existing_service_dispatch() {
        use crate::iokit::{
            building_registry, g_conns, serve, tests::REGISTRY_TEST_LOCK, Kobj, ObjectList, Registry, REGISTRY_READY,
        };
        use crate::{bsd_sysctl, ipc, shm, vm};
        use std::sync::atomic::Ordering;

        // 0x19 GetEnvironmentVariable: vars 16 and 20 -> kIOReturnNotFound, others -> 4 zero bytes.
        for absent in [16u32, 20] {
            let mut req = request(0x19);
            req.extend_from_slice(&absent.to_le_bytes());
            assert_eq!(command(&req), Err(kIOReturnNotFound));
            assert_eq!(invoke(&method(&req, 4)), Err(kIOReturnNotFound));
        }
        for present in [0u32, 1, 15, 17, 19, 21] {
            let mut req = request(0x19);
            req.extend_from_slice(&present.to_le_bytes());
            assert_eq!(command(&req), Ok(vec![0; 4]));
            assert_eq!(invoke(&method(&req, 3)), Err(kIOReturnNoSpace));
            let wire = invoke(&method(&req, 4)).unwrap();
            assert_eq!(&wire[..8], &[4, 0, 0, 0, 0, 0, 0, 0]);
        }
        // Short 0x19 body (no variable id) is not treated as absent.
        assert_eq!(command(&request(0x19)), Ok(vec![0; 4]));

        // 0x29 ContextGetData -> 4 zero bytes.
        let mut get_data = request(0x29);
        get_data.extend_from_slice(&[1; 16]);
        assert_eq!(command(&get_data), Ok(vec![0; 4]));
        assert_eq!(invoke(&method(&get_data, 3)), Err(kIOReturnNoSpace));
        assert_eq!(&invoke(&method(&get_data, 4)).unwrap()[..8], &[4, 0, 0, 0, 0, 0, 0, 0]);

        // 0x05 ContextAddCredentialWithScope -> 0-byte success.
        let mut add_cred = request(0x05);
        add_cred.extend_from_slice(&[2; 16]);
        add_cred.extend_from_slice(&[9, 8, 7, 6]);
        assert_eq!(command(&add_cred), Ok(Vec::new()));
        assert_eq!(&invoke(&method(&add_cred, 0)).unwrap()[..4], &0u32.to_le_bytes());

        // 0x33 SEPControl: {1, 2, 0} -> u32(0x200) + 0x200 zero bytes; {1, 1, 0} -> u32(0).
        let build_sep = |params: &[(u32, &[u8])], input: &[u32]| {
            let mut req = request(0x33);
            req.extend_from_slice(&[3; 16]);
            req.extend_from_slice(&(params.len() as u32).to_le_bytes());
            for &(ty, data) in params {
                req.extend_from_slice(&ty.to_le_bytes());
                req.extend_from_slice(&(data.len() as u32).to_le_bytes());
                req.extend_from_slice(data);
            }
            req.extend_from_slice(&((input.len() * 4) as u32).to_le_bytes());
            for &w in input {
                req.extend_from_slice(&w.to_le_bytes());
            }
            req
        };
        let ratchet = build_sep(&[(1, &[0xaa, 0xbb])], &[1, 2, 0]);
        let reply = command(&ratchet).unwrap();
        assert_eq!(reply.len(), 4 + RATCHET_STATE_SIZE as usize);
        assert_eq!(&reply[..4], &RATCHET_STATE_SIZE.to_le_bytes());
        assert!(reply[4..].iter().all(|&b| b == 0));
        assert_eq!(invoke(&method(&ratchet, 4 + RATCHET_STATE_SIZE - 1)), Err(kIOReturnNoSpace));
        let wire = invoke(&method(&ratchet, 4 + RATCHET_STATE_SIZE)).unwrap();
        assert_eq!(
            &wire[..8],
            &[(4 + RATCHET_STATE_SIZE) as u8, ((4 + RATCHET_STATE_SIZE) >> 8) as u8, 0, 0, 0, 2, 0, 0]
        );

        let reset = build_sep(&[], &[1, 1, 0]);
        assert_eq!(command(&reset), Ok(vec![0; 4]));
        assert_eq!(command(&ratchet[..24]), Err(kIOReturnBadArgument));

        // Pre-existing macOS AppleCredentialManager node (name == "AppleCredentialManager", !local)
        // must dispatch through ACM open + method handlers cleanly.
        let _registry = REGISTRY_TEST_LOCK.lock().unwrap();
        let _ipc = shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        shm::init();
        ipc::init(1);
        let loaded = REGISTRY_READY.swap(true, Ordering::AcqRel);
        let mut tree = Registry::empty();
        tree.g_nodes.push(Node { cls: b"IOResources".to_vec(), id: 10, children: vec![1], ..Default::default() });
        tree.g_nodes.push(Node {
            name: CLASS.to_vec(),
            cls: CLASS.to_vec(),
            chain: chain(&[CLASS, b"IOService", b"IORegistryEntry", b"OSObject"]),
            id: 11,
            planes: 1,
            parent: 0,
            ..Default::default()
        });
        assert!(!local(&tree.g_nodes[1]));
        assert!(handles(&tree.g_nodes[1]));
        let saved = std::mem::replace(building_registry(), tree);
        // SAFETY: the fixture owns the registry and connection table until restored below.
        let conns = unsafe { g_conns.get().replace(ObjectList::new()) };
        let page = vm::test_guest_page();
        let dispatch = |kind, id, kobj_data, bytes: &[u8]| {
            assert!(bsd_sysctl::copy_out(page, bytes.as_ptr().cast(), bytes.len()));
            let rq =
                Request { id, kobj_data, data: page as *const u8, data_size: bytes.len() as u32, ..Default::default() };
            let mut out = ReplySpec::default();
            assert!(serve(kind, &rq, &mut out));
            out
        };
        assert_eq!(dispatch(Kobj::kIoObject, 2862, 1, &1u32.to_le_bytes()).ret, kIOReturnUnsupported);
        let open = dispatch(Kobj::kIoObject, 2862, 1, &[0; 4]);
        assert_eq!(open.ret, 0);
        let mut slot = 0;
        assert_eq!(ipc::kobject_of(open.ports[0], Some(&mut slot)), Kobj::kIoConnect);
        let mut env16 = request(0x19);
        env16.extend_from_slice(&16u32.to_le_bytes());
        assert_eq!(dispatch(Kobj::kIoConnect, 2865, slot, &method(&env16, 4)).ret, kIOReturnNotFound);
        let sep_reply = dispatch(Kobj::kIoConnect, 2865, slot, &method(&ratchet, 4 + RATCHET_STATE_SIZE));
        assert_eq!(sep_reply.ret, 0);
        assert_eq!(u32::from_le_bytes(sep_reply.payload[0..4].try_into().unwrap()), 4 + RATCHET_STATE_SIZE);
        assert_eq!(u32::from_le_bytes(sep_reply.payload[4..8].try_into().unwrap()), RATCHET_STATE_SIZE);
        assert_eq!(ipc::port_deallocate(open.ports[0]), 0);
        // SAFETY: this test owns the page and retains both locks.
        unsafe {
            assert_eq!(libc::munmap(page as *mut _, vm::kPage as usize), 0);
            *g_conns.get() = conns;
        }
        *building_registry() = saved;
        REGISTRY_READY.store(loaded, Ordering::Release);
    }
}
