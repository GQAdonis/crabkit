//! SIP: trunks and dispatch rules in Redis (livekit-server's `sip_*` hashes),
//! LiveKit's validation, conflict checks, inbound matching and dispatch
//! evaluation (`protocol/sip`), and the IOInfo SIP handlers.

#![allow(deprecated)] // legacy proto fields (media_encryption, flat CreateSIPDispatchRule fields) are still on the wire

use std::collections::HashMap;
use std::net::IpAddr;

use crabkit_proto::{self as pb, Message, rpc};
use crabkit_psrpc::{Code, Error};

use crate::{Io, decode_err, redis_err};

pub const SIP_TRUNK_KEY: &str = "sip_trunk";
pub const SIP_INBOUND_TRUNK_KEY: &str = "sip_inbound_trunk";
pub const SIP_OUTBOUND_TRUNK_KEY: &str = "sip_outbound_trunk";
pub const SIP_DISPATCH_RULE_KEY: &str = "sip_dispatch_rule";

pub const ATTR_CALL_ID: &str = "sip.callID";
pub const ATTR_TRUNK_ID: &str = "sip.trunkID";
pub const ATTR_RULE_ID: &str = "sip.ruleID";
pub const ATTR_TRUNK_NUMBER: &str = "sip.trunkPhoneNumber";
pub const ATTR_PHONE_NUMBER: &str = "sip.phoneNumber";
pub const ATTR_HOST_NAME: &str = "sip.hostname";

pub fn trunk_not_found() -> Error {
    Error::new(Code::NotFound, "requested sip trunk does not exist")
}

pub fn rule_not_found() -> Error {
    Error::new(Code::NotFound, "requested sip dispatch rule does not exist")
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(Code::InvalidArgument, msg)
}

/// LiveKit `NormalizeNumber`: `+` and digits only for phone-like numbers.
pub fn normalize_number(num: &str) -> String {
    if num.is_empty() {
        return String::new();
    }
    let rest = num.strip_prefix('+').unwrap_or(num);
    let phone_like = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | '(' | ')'));
    if !phone_like {
        return num.to_owned();
    }
    let digits: String = num.chars().filter(|c| !matches!(c, ' ' | '-' | '(' | ')')).collect();
    if digits.starts_with('+') { digits } else { format!("+{digits}") }
}

// ------------------------------------------------------------ conversions

pub fn legacy_as_inbound(p: &pb::SipTrunkInfo) -> Option<pb::SipInboundTrunkInfo> {
    if p.kind == pb::sip_trunk_info::TrunkKind::TrunkOutbound as i32 {
        return None;
    }
    Some(pb::SipInboundTrunkInfo {
        sip_trunk_id: p.sip_trunk_id.clone(),
        name: p.name.clone(),
        metadata: p.metadata.clone(),
        numbers: if !p.outbound_number.is_empty() { vec![p.outbound_number.clone()] } else { Default::default() },
        allowed_addresses: p.inbound_addresses.clone(),
        allowed_numbers: p.inbound_numbers.clone(),
        auth_username: p.inbound_username.clone(),
        auth_password: p.inbound_password.clone(),
        ..Default::default()
    })
}

pub fn legacy_as_outbound(p: &pb::SipTrunkInfo) -> Option<pb::SipOutboundTrunkInfo> {
    if p.kind == pb::sip_trunk_info::TrunkKind::TrunkInbound as i32 {
        return None;
    }
    Some(pb::SipOutboundTrunkInfo {
        sip_trunk_id: p.sip_trunk_id.clone(),
        name: p.name.clone(),
        metadata: p.metadata.clone(),
        address: p.outbound_address.clone(),
        transport: p.transport,
        numbers: if !p.outbound_number.is_empty() { vec![p.outbound_number.clone()] } else { Default::default() },
        auth_username: p.outbound_username.clone(),
        auth_password: p.outbound_password.clone(),
        ..Default::default()
    })
}

pub fn inbound_as_legacy(p: &pb::SipInboundTrunkInfo) -> pb::SipTrunkInfo {
    pb::SipTrunkInfo {
        sip_trunk_id: p.sip_trunk_id.clone(),
        kind: pb::sip_trunk_info::TrunkKind::TrunkInbound as i32,
        name: p.name.clone(),
        metadata: p.metadata.clone(),
        outbound_number: p.numbers.first().cloned().unwrap_or_default(),
        inbound_addresses: p.allowed_addresses.clone(),
        inbound_numbers: p.allowed_numbers.clone(),
        inbound_username: p.auth_username.clone(),
        inbound_password: p.auth_password.clone(),
        ..Default::default()
    }
}

pub fn outbound_as_legacy(p: &pb::SipOutboundTrunkInfo) -> pb::SipTrunkInfo {
    pb::SipTrunkInfo {
        sip_trunk_id: p.sip_trunk_id.clone(),
        kind: pb::sip_trunk_info::TrunkKind::TrunkOutbound as i32,
        name: p.name.clone(),
        metadata: p.metadata.clone(),
        outbound_address: p.address.clone(),
        transport: p.transport,
        outbound_number: p.numbers.first().cloned().unwrap_or_default(),
        outbound_username: p.auth_username.clone(),
        outbound_password: p.auth_password.clone(),
        ..Default::default()
    }
}

// ------------------------------------------------------------ media / upgrade

/// `SIPMediaConfig.UpgradeWith`: a media config always exists afterwards and
/// carries the legacy encryption setting.
pub fn upgrade_media(media: &mut Option<pb::SipMediaConfig>, enc: i32) {
    let m = media.get_or_insert_with(Default::default);
    if m.encryption.is_none() && enc != pb::SipMediaEncryption::SipMediaEncryptDisable as i32 {
        m.encryption = Some(enc);
    }
}

/// `SIPMediaConfig.Merge`: `b` overrides `a`.
pub fn merge_media(a: Option<pb::SipMediaConfig>, b: Option<pb::SipMediaConfig>) -> Option<pb::SipMediaConfig> {
    let (Some(a), Some(b)) = (&a, &b) else { return b.or(a) };
    let mut r = b.clone();
    r.encryption = match (a.encryption, b.encryption) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => Some(if x == y || y == pb::SipMediaEncryption::SipMediaEncryptDisable as i32 { x } else { y }),
    };
    if b.media_timeout.is_none() {
        r.media_timeout = a.media_timeout;
    }
    if b.codecs.is_empty() {
        r.only_listed_codecs = a.only_listed_codecs;
        r.codecs = a.codecs.clone();
    }
    Some(r)
}

fn validate_media(m: &Option<pb::SipMediaConfig>) -> Result<(), Error> {
    let Some(m) = m else { return Ok(()) };
    for c in &m.codecs {
        if c.name.is_empty() {
            return Err(invalid("missing codec name"));
        }
        if c.name.contains([' ', '\t', '\n', '\r']) {
            return Err(invalid("invalid codec name"));
        }
        if c.name.contains('/') {
            return Err(invalid("codec name must not contain '/'"));
        }
    }
    if let Some(t) = &m.media_timeout
        && (t.seconds < 0 || t.nanos < 0) {
            return Err(invalid("media_timeout must not be negative"));
        }
    Ok(())
}

// ------------------------------------------------------------ headers

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-.!%*_+`'~".contains(c)
}

fn validate_chars(s: &str, ok: impl Fn(char) -> bool, utf8: bool) -> Result<(), String> {
    for c in s.chars() {
        if (c as u32) >= 128 {
            if utf8 {
                continue;
            }
            return Err(format!("char {} out of range, consider explicilty adding utf8 characters", c as u32));
        }
        if !ok(c) {
            return Err(format!("char {} not allowed", c as u32));
        }
    }
    Ok(())
}

const FORBIDDEN_HEADERS: &[&str] = &[
    "accept", "accept-encoding", "accept-language", "allow", "allow-events", "call-id", "contact", "content-encoding",
    "content-length", "content-type", "cseq", "event", "expires", "from", "max-forwards", "record-route", "refer-to",
    "reply-to", "k", "l", "m", "o", "r", "t", "u", "v",
];

fn validate_header_name(name: &str, restrict: bool) -> Result<(), String> {
    if name.is_empty() {
        return Err("header name cannot be empty".into());
    }
    if name.len() > 255 {
        return Err("header name too long (max 255 characters)".into());
    }
    validate_chars(name, token_char, false).map_err(|e| format!("header name {name} contains invalid characters: {e}"))?;
    if restrict && FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(format!("header name {name} not supported"));
    }
    Ok(())
}

fn validate_headers(headers: &HashMap<String, String>) -> Result<(), Error> {
    for (name, value) in headers {
        validate_header_name(name, true).map_err(|e| invalid(format!("invalid header name: {e}")))?;
        if value.len() > 4096 {
            return Err(invalid(format!("invalid header value for {name}: header {name}: value too long (max 4096 characters)")));
        }
        validate_chars(value, |c| c == '\t' || (' '..='~').contains(&c), true)
            .map_err(|e| invalid(format!("invalid header value for {name}: header {name}: value: {e}")))?;
    }
    Ok(())
}

fn validate_header_maps(a2h: &HashMap<String, String>, h2a: &HashMap<String, String>) -> Result<(), Error> {
    for h in a2h.values().chain(h2a.keys()) {
        validate_header_name(h, false).map_err(|e| invalid(format!("invalid header name: {e}")))?;
    }
    Ok(())
}

fn validate_hostname(value: &str, field: &str) -> Result<(), Error> {
    if value.contains("transport=") {
        return Err(invalid(format!("{field} should not contain transport parameter")));
    }
    if value.contains(['@', ';']) || value.starts_with("sip:") || value.starts_with("sips:") {
        return Err(invalid(format!("{field} should be a hostname or IP, not SIP URI")));
    }
    Ok(())
}

// ------------------------------------------------------------ addresses

/// `ParseSIPAllowedAddress`: an IP or CIDR (network, prefix bits).
pub fn parse_allowed_address(a: &str) -> Result<(IpAddr, u8), String> {
    let err = || format!("invalid allowed address {a:?}: must be an IP address or CIDR block");
    let (ip, bits) = match a.split_once('/') {
        Some((ip, bits)) => {
            let ip: IpAddr = ip.parse().map_err(|_| err())?;
            let bits: u8 = bits.parse().map_err(|_| err())?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            if bits > max {
                return Err(err());
            }
            (ip, bits)
        }
        None => {
            if a.contains('%') {
                return Err(format!("invalid allowed address {a:?}: IPv6 zones are not allowed"));
            }
            let ip: IpAddr = a.parse().map_err(|_| err())?;
            (ip, if ip.is_ipv4() { 32 } else { 128 })
        }
    };
    if let IpAddr::V6(v6) = ip
        && v6.to_ipv4_mapped().is_some() {
            return Err(format!(
                "invalid allowed address {a:?}: use the IPv4 form instead of an IPv4-mapped IPv6 address"
            ));
        }
    Ok((ip, bits))
}

fn prefix_contains(net: IpAddr, bits: u8, ip: IpAddr) -> bool {
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) => {
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - u32::from(bits)) };
            u32::from(n) & mask == u32::from(i) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(i)) => {
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - u32::from(bits)) };
            u128::from(n) & mask == u128::from(i) & mask
        }
        _ => false,
    }
}

fn validate_allowed_addresses(addrs: &[String]) -> Result<(), String> {
    let errs: Vec<String> = addrs.iter().filter_map(|a| parse_allowed_address(a).err()).collect();
    if errs.is_empty() { Ok(()) } else { Err(errs.join("\n")) }
}

/// Non-strict address matching (`matchAddrMasks`): IP masks or the From host.
fn match_addresses(src: &str, host: &str, masks: &[String]) -> bool {
    let Ok(ip) = src.parse::<IpAddr>() else { return true };
    let masks: Vec<&String> = masks
        .iter()
        .filter(|m| !m.contains(['(', ')', '+', '*', ';', ',', ' ', '\t', '\n', '\r']) && !m.contains("://"))
        .collect();
    if masks.is_empty() {
        return true;
    }
    for m in masks {
        let (addr, bits) = match m.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (m.as_str(), None),
        };
        let addr = addr.trim_start_matches('[').trim_end_matches(']');
        let parsed = addr.parse::<IpAddr>().ok().and_then(|net| {
            let max = if net.is_ipv4() { 32 } else { 128 };
            let bits = match bits {
                Some(b) => b.parse::<u8>().ok().filter(|b| *b <= max)?,
                None => max,
            };
            Some((net, bits))
        });
        match parsed {
            Some((net, bits)) => {
                if prefix_contains(net, bits, ip) {
                    return true;
                }
            }
            None if m.as_str() == host => return true,
            None => {}
        }
    }
    false
}

fn match_numbers(num: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let norm = normalize_number(num);
    allowed.iter().any(|a| a == num || normalize_number(a) == norm)
}

// ------------------------------------------------------------ validation

/// `SIPInboundTrunkInfo.validateResult`.
pub fn validate_inbound(p: &pb::SipInboundTrunkInfo, enforce_addresses: bool) -> Result<(), Error> {
    let has_auth = !p.auth_username.is_empty() || !p.auth_password.is_empty();
    if !has_auth && p.allowed_addresses.is_empty() && p.numbers.is_empty() {
        return Err(invalid(
            "for security, one of the fields must be set: AuthUsername+AuthPassword, AllowedAddresses or Numbers",
        ));
    }
    validate_media(&p.media)?;
    let c = p.ringing_timeout_status;
    if c != 0 && !(400..=699).contains(&c) {
        return Err(invalid(format!("ringing timeout status must be 4xx-6xx, got {c}")));
    }
    if let Err(e) = validate_allowed_addresses(&p.allowed_addresses) {
        if enforce_addresses {
            return Err(invalid(e));
        }
        tracing::warn!("soft validation failure: {e}");
    }
    validate_headers(&p.headers)?;
    validate_header_maps(&p.attributes_to_headers, &p.headers_to_attributes)
}

/// `SIPOutboundTrunkInfo.ValidateResult`.
pub fn validate_outbound(p: &pb::SipOutboundTrunkInfo) -> Result<(), Error> {
    if p.numbers.is_empty() {
        return Err(invalid("no trunk numbers specified"));
    }
    if p.address.is_empty() {
        return Err(invalid("no outbound address specified"));
    }
    validate_hostname(&p.address, "trunk address")?;
    validate_hostname(&p.from_host, "from_host")?;
    validate_headers(&p.headers)?;
    validate_header_maps(&p.attributes_to_headers, &p.headers_to_attributes)?;
    validate_media(&p.media)
}

pub fn validate_list_update(u: &Option<pb::ListUpdate>) -> Result<(), Error> {
    let Some(u) = u else { return Ok(()) };
    let change = u.set.len() + u.add.len() + u.remove.len() > 0;
    if !u.clear && !change {
        return Err(invalid("unsupported list update operation"));
    }
    if u.clear && change {
        return Err(invalid("cannot clear and change the list at the same time"));
    }
    if !u.set.is_empty() && u.add.len() + u.remove.len() > 0 {
        return Err(invalid("cannot set and change the list at the same time"));
    }
    if u.set.iter().chain(&u.add).chain(&u.remove).any(String::is_empty) {
        return Err(invalid("empty element in the list"));
    }
    Ok(())
}

pub fn apply_list_update(dst: &mut Vec<String>, u: &Option<pb::ListUpdate>) {
    let Some(u) = u else { return };
    if u.clear {
        dst.clear();
        return;
    }
    if !u.set.is_empty() {
        *dst = u.set.clone();
        return;
    }
    for v in &u.remove {
        if let Some(i) = dst.iter().position(|x| x == v) {
            dst.remove(i);
        }
    }
    for v in &u.add {
        if !dst.contains(v) {
            dst.push(v.clone());
        }
    }
}

fn apply<T: Clone>(dst: &mut T, v: &Option<T>) {
    if let Some(v) = v {
        *dst = v.clone();
    }
}

/// `updateMediaConfig`.
fn update_media(
    dst_media: &mut Option<pb::SipMediaConfig>,
    dst_enc: &mut i32,
    media: &Option<pb::SipMediaConfig>,
    enc: &Option<i32>,
) {
    if media.is_some() {
        *dst_media = media.clone();
    }
    apply(dst_enc, enc);
    upgrade_media(dst_media, *dst_enc);
    if let Some(m) = dst_media {
        *dst_enc = m.encryption.unwrap_or(0);
    }
}

/// Apply an inbound trunk update action (`ApplyResultAddresses`).
pub fn apply_inbound_update(
    info: &pb::SipInboundTrunkInfo,
    id: &str,
    action: &pb::update_sip_inbound_trunk_request::Action,
) -> Result<pb::SipInboundTrunkInfo, Error> {
    use pb::update_sip_inbound_trunk_request::Action as A;
    match action {
        A::Replace(r) => {
            let mut v = r.clone();
            if !info.sip_trunk_id.is_empty() {
                v.sip_trunk_id = info.sip_trunk_id.clone();
            }
            validate_inbound(&v, true)?;
            Ok(v)
        }
        A::Update(u) => {
            for l in [&u.numbers, &u.allowed_addresses, &u.allowed_numbers] {
                validate_list_update(l)?;
            }
            if let Some(a) = &u.allowed_addresses {
                let all: Vec<String> = a.set.iter().chain(&a.add).cloned().collect();
                validate_allowed_addresses(&all).map_err(invalid)?;
            }
            validate_media(&u.media)?;
            let mut v = info.clone();
            apply_list_update(&mut v.numbers, &u.numbers);
            apply_list_update(&mut v.allowed_addresses, &u.allowed_addresses);
            apply_list_update(&mut v.allowed_numbers, &u.allowed_numbers);
            apply(&mut v.auth_username, &u.auth_username);
            apply(&mut v.auth_password, &u.auth_password);
            apply(&mut v.auth_realm, &u.auth_realm);
            apply(&mut v.name, &u.name);
            apply(&mut v.metadata, &u.metadata);
            update_media(&mut v.media, &mut v.media_encryption, &u.media, &u.media_encryption);
            validate_inbound(&v, false)?;
            let _ = id;
            Ok(v)
        }
    }
}

pub fn apply_outbound_update(
    info: &pb::SipOutboundTrunkInfo,
    action: &pb::update_sip_outbound_trunk_request::Action,
) -> Result<pb::SipOutboundTrunkInfo, Error> {
    use pb::update_sip_outbound_trunk_request::Action as A;
    match action {
        A::Replace(r) => {
            let mut v = r.clone();
            if !info.sip_trunk_id.is_empty() {
                v.sip_trunk_id = info.sip_trunk_id.clone();
            }
            validate_outbound(&v)?;
            Ok(v)
        }
        A::Update(u) => {
            validate_list_update(&u.numbers)?;
            validate_media(&u.media)?;
            let mut v = info.clone();
            apply(&mut v.address, &u.address);
            apply(&mut v.transport, &u.transport);
            apply(&mut v.destination_country, &u.destination_country);
            apply_list_update(&mut v.numbers, &u.numbers);
            apply(&mut v.auth_username, &u.auth_username);
            apply(&mut v.auth_password, &u.auth_password);
            apply(&mut v.name, &u.name);
            apply(&mut v.metadata, &u.metadata);
            apply(&mut v.from_host, &u.from_host);
            update_media(&mut v.media, &mut v.media_encryption, &u.media, &u.media_encryption);
            validate_outbound(&v)?;
            Ok(v)
        }
    }
}

pub fn validate_rule(p: &pb::SipDispatchRuleInfo) -> Result<(), Error> {
    if p.rule.is_none() {
        return Err(invalid("missing rule"));
    }
    validate_media(&p.media)
}

/// `CreateSIPDispatchRuleRequest.DispatchRuleInfo`.
pub fn create_rule_info(r: &pb::CreateSipDispatchRuleRequest) -> pb::SipDispatchRuleInfo {
    if let Some(d) = &r.dispatch_rule {
        return d.clone();
    }
    pb::SipDispatchRuleInfo {
        rule: r.rule.clone(),
        trunk_ids: r.trunk_ids.clone(),
        inbound_numbers: r.inbound_numbers.clone(),
        hide_phone_number: r.hide_phone_number,
        name: r.name.clone(),
        metadata: r.metadata.clone(),
        attributes: r.attributes.clone(),
        room_preset: r.room_preset.clone(),
        room_config: r.room_config.clone(),
        ..Default::default()
    }
}

pub fn apply_rule_update(
    info: &pb::SipDispatchRuleInfo,
    action: &pb::update_sip_dispatch_rule_request::Action,
) -> Result<pb::SipDispatchRuleInfo, Error> {
    use pb::update_sip_dispatch_rule_request::Action as A;
    match action {
        A::Replace(r) => {
            let mut v = r.clone();
            if !info.sip_dispatch_rule_id.is_empty() {
                v.sip_dispatch_rule_id = info.sip_dispatch_rule_id.clone();
            }
            validate_rule(&v)?;
            Ok(v)
        }
        A::Update(u) => {
            validate_list_update(&u.trunk_ids)?;
            validate_media(&u.media)?;
            let mut v = info.clone();
            apply_list_update(&mut v.trunk_ids, &u.trunk_ids);
            if u.rule.is_some() {
                v.rule = u.rule.clone();
            }
            apply(&mut v.name, &u.name);
            apply(&mut v.metadata, &u.metadata);
            for (k, val) in &u.attributes {
                if val.is_empty() {
                    v.attributes.remove(k);
                } else {
                    v.attributes.insert(k.clone(), val.clone());
                }
            }
            update_media(&mut v.media, &mut v.media_encryption, &u.media, &u.media_encryption);
            validate_rule(&v)?;
            Ok(v)
        }
    }
}

// ------------------------------------------------------------ rules

/// (room or prefix, pin)
pub fn pin_and_room(info: &pb::SipDispatchRuleInfo) -> Result<(String, String), Error> {
    use pb::sip_dispatch_rule::Rule as R;
    match info.rule.as_ref().and_then(|r| r.rule.as_ref()) {
        Some(R::DispatchRuleDirect(d)) => Ok((d.room_name.clone(), d.pin.clone())),
        Some(R::DispatchRuleIndividual(d)) => Ok((d.room_prefix.clone(), d.pin.clone())),
        Some(R::DispatchRuleCallee(d)) => Ok((d.room_prefix.clone(), d.pin.clone())),
        None => Err(invalid("unsupported SIP Dispatch Rule: <nil>")),
    }
}

pub fn rule_priority(info: &pb::SipDispatchRuleInfo) -> i32 {
    use pb::sip_dispatch_rule::Rule as R;
    let mut p = match info.rule.as_ref().and_then(|r| r.rule.as_ref()) {
        Some(R::DispatchRuleDirect(d)) => {
            if d.pin.is_empty() {
                100
            } else {
                0
            }
        }
        Some(R::DispatchRuleIndividual(d)) => {
            if d.pin.is_empty() {
                101
            } else {
                1
            }
        }
        Some(R::DispatchRuleCallee(d)) => {
            if d.pin.is_empty() {
                102
            } else {
                2
            }
        }
        None => return i32::MAX,
    };
    if info.inbound_numbers.is_empty() {
        p += 1000;
    }
    if info.numbers.is_empty() {
        p += 1000;
    }
    p
}

fn higher_priority(a: &pb::SipDispatchRuleInfo, b: &pb::SipDispatchRuleInfo) -> bool {
    let (pa, pb_) = (rule_priority(a), rule_priority(b));
    if pa != pb_ {
        return pa < pb_;
    }
    let ra = pin_and_room(a).map(|x| x.0).unwrap_or_default();
    let rb = pin_and_room(b).map(|x| x.0).unwrap_or_default();
    ra < rb
}

fn print_id(s: &str) -> &str {
    if s.is_empty() { "<new>" } else { s }
}

fn print_numbers(n: &[String]) -> String {
    if n.is_empty() {
        "<any>".into()
    } else {
        format!("[{}]", n.iter().map(|x| format!("{x:?}")).collect::<Vec<_>>().join(" "))
    }
}

/// `ValidateDispatchRulesIter`: no two rules for the same trunk, inbound
/// number, number and PIN.
pub fn validate_rules<'a>(rules: impl IntoIterator<Item = &'a pb::SipDispatchRuleInfo>) -> Result<(), Error> {
    let mut seen: HashMap<(String, String, String, String), &pb::SipDispatchRuleInfo> = HashMap::new();
    for r in rules {
        let (_, pin) = pin_and_room(r)?;
        let one = [String::new()];
        let trunks: &[String] = if r.trunk_ids.is_empty() { &one } else { &r.trunk_ids };
        let inbound: &[String] = if r.inbound_numbers.is_empty() { &one } else { &r.inbound_numbers };
        let numbers: &[String] = if r.numbers.is_empty() { &one } else { &r.numbers };
        for t in trunks {
            for i in inbound {
                for n in numbers {
                    let key = (pin.clone(), t.clone(), normalize_number(i), normalize_number(n));
                    if let Some(r2) = seen.get(&key) {
                        let name = if r2.name.is_empty() { "<blank name>" } else { &r2.name };
                        return Err(invalid(format!(
                            "Dispatch rule for the same trunk, inbound number, number, and PIN combination already exists in dispatch rule {:?} {:?}",
                            print_id(&r2.sip_dispatch_rule_id),
                            name
                        )));
                    }
                    seen.insert(key, r);
                }
            }
        }
    }
    Ok(())
}

/// `ValidateTrunksIter`: inbound trunks must not overlap (numbers, allowed numbers).
pub fn validate_trunks<'a>(trunks: impl IntoIterator<Item = &'a pb::SipInboundTrunkInfo>) -> Result<(), Error> {
    let mut by_number: HashMap<String, HashMap<String, &pb::SipInboundTrunkInfo>> = HashMap::new();
    for t in trunks {
        let keys: Vec<String> = if t.numbers.is_empty() {
            vec![String::new()]
        } else {
            let mut v: Vec<String> = Vec::new();
            for n in &t.numbers {
                let k = normalize_number(n);
                if !v.contains(&k) {
                    v.push(k);
                }
            }
            v
        };
        for k in keys {
            let by_inbound = by_number.entry(k).or_default();
            if t.allowed_numbers.is_empty() {
                if let Some(t2) = by_inbound.get("")
                    && t2.sip_trunk_id != t.sip_trunk_id {
                        return Err(invalid(format!(
                            "Conflicting inbound SIP Trunks: {:?} and {:?}, using the same number(s) {} without AllowedNumbers set",
                            print_id(&t.sip_trunk_id),
                            print_id(&t2.sip_trunk_id),
                            print_numbers(&t.numbers)
                        )));
                    }
                by_inbound.insert(String::new(), t);
            } else {
                let mut seen = Vec::new();
                for num in &t.allowed_numbers {
                    let ik = normalize_number(num);
                    if seen.contains(&ik) {
                        continue;
                    }
                    seen.push(ik.clone());
                    if let Some(t2) = by_inbound.get(&ik)
                        && t2.sip_trunk_id != t.sip_trunk_id {
                            return Err(invalid(format!(
                                "Conflicting inbound SIP Trunks: {:?} and {:?}, using the same number(s) {} and AllowedNumber {:?}",
                                print_id(&t.sip_trunk_id),
                                print_id(&t2.sip_trunk_id),
                                print_numbers(&t.numbers),
                                num
                            )));
                        }
                    by_inbound.insert(ik, t);
                }
            }
        }
    }
    Ok(())
}

/// `MatchTrunkDetailed` (non-strict addresses, conflicts are errors).
pub fn match_trunk<'a>(
    trunks: impl IntoIterator<Item = &'a pb::SipInboundTrunkInfo>,
    call: &rpc::SipCall,
) -> Result<Option<&'a pb::SipInboundTrunkInfo>, Error> {
    let from = call.from.as_ref().map(|u| (u.user.as_str(), u.host.as_str())).unwrap_or_default();
    let to = call.to.as_ref().map(|u| u.user.as_str()).unwrap_or_default();
    let called = normalize_number(to);
    let mut selected = None;
    let mut default = None;
    let mut defaults = 0;
    for tr in trunks {
        if !match_numbers(from.0, &tr.allowed_numbers) {
            continue;
        }
        if !match_addresses(&call.source_ip, from.1, &tr.allowed_addresses) {
            continue;
        }
        if tr.numbers.is_empty() {
            default = Some(tr);
            defaults += 1;
        } else if tr.numbers.iter().any(|n| n == to || normalize_number(n) == called) {
            if selected.is_some() {
                return Err(Error::new(Code::FailedPrecondition, format!("Multiple SIP Trunks matched for {to:?}")));
            }
            selected = Some(tr);
        }
    }
    if selected.is_some() {
        return Ok(selected);
    }
    if defaults > 1 {
        return Err(Error::new(Code::FailedPrecondition, format!("Multiple default SIP Trunks matched for {to:?}")));
    }
    Ok(default)
}

fn no_dispatch(no_rules: bool, no_trunks: bool, called: &str) -> Error {
    let msg = if no_rules {
        "No SIP Dispatch Rules defined".to_owned()
    } else if no_trunks {
        format!("No SIP Trunk or Dispatch Rules matched for {called:?}")
    } else {
        format!("No SIP Dispatch Rules matched for {called:?}")
    };
    Error::new(Code::FailedPrecondition, msg)
}

/// `MatchDispatchRuleIter`; `Err((error, no_match))`.
pub fn match_dispatch_rule<'a>(
    trunk: Option<&pb::SipInboundTrunkInfo>,
    rules: &'a [pb::SipDispatchRuleInfo],
    req: &rpc::EvaluateSipDispatchRulesRequest,
) -> Result<&'a pb::SipDispatchRuleInfo, (Error, bool)> {
    validate_rules(rules).map_err(|e| (e, false))?;
    let (mut specific, mut specific_n, mut default, mut default_n) = (None::<&pb::SipDispatchRuleInfo>, 0, None::<&pb::SipDispatchRuleInfo>, 0);
    #[allow(deprecated)]
    let (calling, called) = (req.calling_number.as_str(), req.called_number.as_str());
    for info in rules {
        if !info.inbound_numbers.is_empty() && !info.inbound_numbers.iter().any(|n| n == calling) {
            continue;
        }
        if !info.numbers.is_empty() && !info.numbers.iter().any(|n| n == called) {
            continue;
        }
        let Ok((_, pin)) = pin_and_room(info) else { continue };
        if req.no_pin {
            if !pin.is_empty() {
                continue;
            }
        } else if !req.pin.is_empty() && (pin.is_empty() || pin != req.pin) {
            continue;
        }
        if info.trunk_ids.is_empty() {
            default_n += 1;
            if default.is_none_or(|d| higher_priority(info, d)) {
                default = Some(info);
            }
            continue;
        }
        let Some(trunk) = trunk else { continue };
        if !info.trunk_ids.contains(&trunk.sip_trunk_id) {
            continue;
        }
        specific_n += 1;
        if specific.is_none_or(|s| higher_priority(info, s)) {
            specific = Some(info);
        }
    }
    if specific_n == 0 && default_n == 0 {
        return Err((no_dispatch(true, trunk.is_none(), called), true));
    }
    specific.or(default).ok_or_else(|| (no_dispatch(false, trunk.is_none(), called), true))
}

/// `EvaluateSIPDispatchRulesRequest.SIPCall`.
#[allow(deprecated)]
pub fn eval_call(req: &rpc::EvaluateSipDispatchRulesRequest) -> rpc::SipCall {
    if let Some(c) = &req.call {
        return c.clone();
    }
    let ip = req.src_address.parse::<std::net::SocketAddr>().map(|a| a.ip().to_string()).unwrap_or(req.src_address.clone());
    let to = pb::SipUri { user: req.called_number.clone(), host: req.called_host.clone(), ..Default::default() };
    rpc::SipCall {
        lk_call_id: req.sip_call_id.clone(),
        source_ip: ip,
        from: Some(pb::SipUri { user: req.calling_number.clone(), host: req.calling_host.clone(), ..Default::default() }),
        address: Some(to.clone()),
        to: Some(to),
        ..Default::default()
    }
}

#[allow(deprecated)]
pub fn auth_call(req: &rpc::GetSipTrunkAuthenticationRequest) -> rpc::SipCall {
    if let Some(c) = &req.call {
        return c.clone();
    }
    let ip = req.src_address.parse::<std::net::SocketAddr>().map(|a| a.ip().to_string()).unwrap_or(req.src_address.clone());
    let to = pb::SipUri { user: req.to.clone(), host: req.to_host.clone(), ..Default::default() };
    rpc::SipCall {
        lk_call_id: req.sip_call_id.clone(),
        source_ip: ip,
        from: Some(pb::SipUri { user: req.from.clone(), host: req.from_host.clone(), ..Default::default() }),
        address: Some(to.clone()),
        to: Some(to),
        ..Default::default()
    }
}

/// `EvaluateDispatchRule`.
pub fn evaluate_dispatch_rule(
    trunk: Option<&pb::SipInboundTrunkInfo>,
    rule: &pb::SipDispatchRuleInfo,
    req: &rpc::EvaluateSipDispatchRulesRequest,
) -> Result<rpc::EvaluateSipDispatchRulesResponse, Error> {
    let mut trunk = trunk.cloned();
    if let Some(t) = trunk.as_mut() {
        upgrade_media(&mut t.media, t.media_encryption);
    }
    let mut rule = rule.clone();
    upgrade_media(&mut rule.media, rule.media_encryption);
    let call = eval_call(req);
    let trunk_id = trunk.as_ref().map_or_else(|| req.sip_trunk_id.clone(), |t| t.sip_trunk_id.clone());
    let mut attrs = rule.attributes.clone();
    attrs.extend(req.extra_attributes.iter().map(|(k, v)| (k.clone(), v.clone())));
    attrs.insert(ATTR_CALL_ID.into(), call.lk_call_id.clone());
    attrs.insert(ATTR_TRUNK_ID.into(), trunk_id.clone());
    let to = call.to.as_ref().map(|u| u.user.clone()).unwrap_or_default();
    let from_uri = call.from.clone().unwrap_or_default();
    let mut from = from_uri.user.clone();
    let mut from_id = format!("sip_{from}");
    if rule.hide_phone_number {
        let h = aws_lc_hash(from_uri.user.as_bytes());
        from_id = format!("sip_{}", hex(&h[..8]));
        let n = if from.len() <= 4 { 1.min(from.len()) } else { 4 };
        from = from[from.len() - n..].to_owned();
    } else {
        attrs.insert(ATTR_PHONE_NUMBER.into(), from_uri.user.clone());
        attrs.insert(ATTR_HOST_NAME.into(), from_uri.host.clone());
        attrs.insert(ATTR_TRUNK_NUMBER.into(), to.clone());
    }
    let from_name = format!("Phone {from}");
    let mut media = None;
    if let Some(t) = &trunk {
        media = merge_media(media, t.media.clone());
    }
    media = merge_media(media, rule.media.clone());
    let enc = media.as_ref().and_then(|m| m.encryption).unwrap_or(0);
    let (mut room, rule_pin) = pin_and_room(&rule)?;
    if !rule_pin.is_empty() {
        if req.pin.is_empty() {
            #[allow(deprecated)]
            return Ok(rpc::EvaluateSipDispatchRulesResponse {
                sip_trunk_id: trunk_id,
                sip_dispatch_rule_id: rule.sip_dispatch_rule_id.clone(),
                result: rpc::SipDispatchResult::RequestPin as i32,
                request_pin: true,
                media_encryption: enc,
                media,
                ..Default::default()
            });
        }
        if rule_pin != req.pin {
            return Err(Error::new(Code::PermissionDenied, "Incorrect PIN for SIP room"));
        }
    }
    use pb::sip_dispatch_rule::Rule as R;
    match rule.rule.as_ref().and_then(|r| r.rule.as_ref()) {
        Some(R::DispatchRuleIndividual(d)) => {
            room = if d.room_prefix.is_empty() { from.clone() } else { format!("{}_{from}", d.room_prefix) };
            if !d.no_randomness {
                room = format!("{room}_{}", crate::guid(""));
            }
        }
        Some(R::DispatchRuleCallee(d)) => {
            room = if d.room_prefix.is_empty() { to.clone() } else { format!("{}_{to}", d.room_prefix) };
            if d.randomize {
                room = format!("{room}_{}", crate::guid(""));
            }
        }
        _ => {}
    }
    attrs.insert(ATTR_RULE_ID.into(), rule.sip_dispatch_rule_id.clone());
    #[allow(deprecated)]
    let mut resp = rpc::EvaluateSipDispatchRulesResponse {
        sip_trunk_id: trunk_id,
        sip_dispatch_rule_id: rule.sip_dispatch_rule_id.clone(),
        result: rpc::SipDispatchResult::Accept as i32,
        room_name: room,
        participant_identity: from_id,
        participant_name: from_name,
        participant_metadata: rule.metadata.clone(),
        participant_attributes: attrs,
        room_preset: rule.room_preset.clone(),
        room_config: rule.room_config.clone(),
        media_encryption: enc,
        media,
        ..Default::default()
    };
    let mut krisp = rule.krisp_enabled;
    if let Some(t) = &trunk {
        resp.headers = t.headers.clone();
        resp.headers_to_attributes = t.headers_to_attributes.clone();
        resp.attributes_to_headers = t.attributes_to_headers.clone();
        resp.include_headers = t.include_headers;
        resp.ringing_timeout = t.ringing_timeout;
        resp.ringing_timeout_status = t.ringing_timeout_status;
        resp.max_call_duration = t.max_call_duration;
        krisp |= t.krisp_enabled;
    }
    if krisp {
        resp.enabled_features.push(pb::SipFeature::KrispEnabled as i32);
    }
    Ok(resp)
}

fn aws_lc_hash(b: &[u8]) -> [u8; 32] {
    let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ------------------------------------------------------------ outbound call

/// `rpc.NewCreateSIPParticipantRequestResult` (empty ws url and token: the
/// SIP service mints its own).
#[allow(deprecated)]
pub fn internal_create_request(
    call_id: &str,
    from_host: &str,
    req: &pb::CreateSipParticipantRequest,
    trunk: Option<&pb::SipOutboundTrunkInfo>,
) -> Result<rpc::InternalCreateSipParticipantRequest, Error> {
    let mut hostname = String::new();
    let mut headers: HashMap<String, String> = HashMap::new();
    let mut include_headers = 0;
    let mut transport = 0;
    let mut destination_country = String::new();
    let (mut auth_user, mut auth_pass) = (String::new(), String::new());
    let (mut h2a, mut a2h) = (HashMap::new(), HashMap::new());
    let mut media = None;
    if let Some(t) = trunk {
        let mut t = t.clone();
        upgrade_media(&mut t.media, t.media_encryption);
        hostname = t.address.clone();
        headers = t.headers.clone();
        include_headers = t.include_headers;
        transport = t.transport;
        destination_country = t.destination_country.clone();
        auth_user = t.auth_username.clone();
        auth_pass = t.auth_password.clone();
        h2a = t.headers_to_attributes.clone();
        a2h = t.attributes_to_headers.clone();
        media = merge_media(media, t.media.clone());
    } else if let Some(t) = &req.trunk {
        hostname = t.hostname.clone();
        transport = t.transport;
        destination_country = t.destination_country.clone();
        auth_user = t.auth_username.clone();
        auth_pass = t.auth_password.clone();
        h2a = t.headers_to_attributes.clone();
        a2h = t.attributes_to_headers.clone();
    }
    let mut number = req.sip_number.clone();
    if number.is_empty() {
        let nums = trunk.map(|t| t.numbers.as_slice()).unwrap_or_default();
        if nums.is_empty() {
            return Err(Error::new(Code::FailedPrecondition, "no numbers on outbound trunk"));
        }
        number = nums[fastrand::usize(..nums.len())].clone();
    }
    if hostname.ends_with("twilio.com") && !number.starts_with('+') {
        number = format!("+{number}");
    }
    let mut attrs = req.participant_attributes.clone();
    attrs.insert(ATTR_CALL_ID.into(), call_id.to_owned());
    let trunk_id = if req.sip_trunk_id.is_empty() {
        trunk.map(|t| t.sip_trunk_id.clone()).unwrap_or_default()
    } else {
        req.sip_trunk_id.clone()
    };
    attrs.insert(ATTR_TRUNK_ID.into(), trunk_id.clone());
    if !req.hide_phone_number {
        attrs.insert(ATTR_PHONE_NUMBER.into(), req.sip_call_to.clone());
        attrs.insert(ATTR_HOST_NAME.into(), hostname.clone());
        attrs.insert(ATTR_TRUNK_NUMBER.into(), number.clone());
    }
    let features = if req.krisp_enabled { vec![pb::SipFeature::KrispEnabled as i32] } else { Vec::new() };
    headers.extend(req.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
    if req.include_headers != 0 {
        include_headers = req.include_headers;
    }
    let identity =
        if req.participant_identity.is_empty() { format!("sip_{}", req.sip_call_to) } else { req.participant_identity.clone() };
    let mut req_media = req.media.clone();
    upgrade_media(&mut req_media, req.media_encryption);
    media = merge_media(media, req_media);
    let dialtone = upgrade_dialtone(req.dialtone, req.play_ringtone || req.play_dialtone);
    Ok(rpc::InternalCreateSipParticipantRequest {
        sip_call_id: call_id.to_owned(),
        sip_trunk_id: trunk_id,
        destination_country,
        sip_request_uri: req.sip_request_uri.clone(),
        sip_from_header: req.sip_from_header.clone(),
        sip_to_header: req.sip_to_header.clone(),
        to_user_override: req.to_user_override.clone(),
        address: hostname,
        hostname: from_host.to_owned(),
        transport,
        number,
        username: auth_user,
        password: auth_pass,
        call_to: req.sip_call_to.clone(),
        room_name: req.room_name.clone(),
        participant_identity: identity,
        participant_name: req.participant_name.clone(),
        participant_metadata: req.participant_metadata.clone(),
        participant_attributes: attrs,
        dtmf: req.dtmf.clone(),
        dialtone,
        play_dialtone: dialtone != pb::SipDialtone::Disabled as i32,
        headers,
        headers_to_attributes: h2a,
        attributes_to_headers: a2h,
        include_headers,
        enabled_features: features,
        ringing_timeout: req.ringing_timeout,
        max_call_duration: req.max_call_duration,
        media_encryption: media.as_ref().and_then(|m| m.encryption).unwrap_or(0),
        media,
        wait_until_answered: req.wait_until_answered,
        display_name: req.display_name.clone(),
        destination: req.destination.clone(),
        ..Default::default()
    })
}

pub fn upgrade_dialtone(tone: i32, play: bool) -> i32 {
    if tone == pb::SipDialtone::Disabled as i32 && play { pb::SipDialtone::Etsi as i32 } else { tone }
}

/// `CreateSIPParticipantRequest.ValidateResult`.
pub fn validate_create_participant(p: &pb::CreateSipParticipantRequest) -> Result<(), Error> {
    if p.sip_trunk_id.is_empty() && p.trunk.is_none() && p.sip_number.is_empty() {
        return Err(invalid("missing sip trunk id and sip number"));
    }
    if let Some(t) = &p.trunk {
        if t.hostname.is_empty() {
            return Err(invalid("no outbound hostname specified"));
        }
        validate_hostname(&t.hostname, "trunk hostname")?;
        validate_hostname(&t.from_host, "from_host")?;
        validate_header_maps(&t.attributes_to_headers, &t.headers_to_attributes)?;
    }
    if p.sip_call_to.is_empty() {
        return Err(invalid("missing sip callee number"));
    }
    if p.sip_call_to.contains('@') {
        return Err(invalid("SipCallTo should be a phone number or SIP user, not a full SIP URI"));
    }
    if !p.to_user_override.is_empty() {
        if p.to_user_override.contains('@') {
            return Err(invalid("ToUserOverride should be a phone number or SIP user, not a full SIP URI"));
        }
        validate_chars(&p.to_user_override, token_char, false)
            .map_err(|e| invalid(format!("ToUserOverride contains invalid characters: {e}")))?;
    }
    if p.room_name.is_empty() {
        return Err(invalid("missing room name"));
    }
    if let Some(d) = &p.display_name
        && d.len() > 128 {
            return Err(invalid("DisplayName too long (max 128 characters)"));
        }
    if let Some(d) = &p.destination {
        if !d.city.is_empty() && d.country.is_empty() && d.region.is_empty() {
            return Err(invalid("if city is specified, country or region must also be specified"));
        }
        if !d.country.is_empty() && (d.country.len() != 2 || !d.country.chars().all(|c| c.is_ascii_uppercase())) {
            return Err(invalid("country must be a valid ISO 3166-1 alpha-2 code (2-letter like 'US', 'IN', 'UK')"));
        }
    }
    validate_headers(&p.headers)?;
    validate_media(&p.media)
}

/// `TransferSIPParticipantRequest.ValidateResult` (normalizes `transfer_to`).
pub fn validate_transfer(p: &mut pb::TransferSipParticipantRequest) -> Result<(), Error> {
    if p.room_name.is_empty() {
        return Err(invalid("missing room name"));
    }
    if p.participant_identity.is_empty() {
        return Err(invalid("missing participant identity"));
    }
    if p.transfer_to.is_empty() {
        return Err(invalid("missing transfer to"));
    }
    let inner = p.transfer_to.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(&p.transfer_to).to_owned();
    let sip = inner.starts_with("sip:") || inner.starts_with("sips:");
    if !sip && !inner.starts_with("tel:") {
        return Err(invalid("transfer_to must be a valid SIP(s) or TEL URI (sip:, sips: or tel:)"));
    }
    p.transfer_to = if sip { format!("<{inner}>") } else { inner };
    validate_headers(&p.headers)
}

// ------------------------------------------------------------ store

impl Io {
    async fn load_one<M: Message + Default>(&self, key: &str, id: &str) -> Result<Option<M>, Error> {
        match self.redis.hget(key, id).await.map_err(redis_err)? {
            Some(b) => M::decode(b.as_slice()).map(Some).map_err(decode_err),
            None => Ok(None),
        }
    }

    async fn load_all<M: Message + Default>(&self, key: &str) -> Result<Vec<M>, Error> {
        let all = self.redis.hgetall(key).await.map_err(redis_err)?;
        all.into_iter().map(|(_, v)| M::decode(v.as_slice()).map_err(decode_err)).collect()
    }

    async fn store_one<M: Message>(&self, key: &str, id: &str, m: &M) -> Result<(), Error> {
        if id.is_empty() {
            return Err(Error::new(Code::Unknown, "id is not set"));
        }
        self.redis.hset(key, id, &m.encode_to_vec()).await.map_err(redis_err)
    }

    pub async fn store_sip_inbound_trunk(&self, t: &pb::SipInboundTrunkInfo) -> Result<(), Error> {
        self.store_one(SIP_INBOUND_TRUNK_KEY, &t.sip_trunk_id, t).await
    }

    pub async fn store_sip_outbound_trunk(&self, t: &pb::SipOutboundTrunkInfo) -> Result<(), Error> {
        self.store_one(SIP_OUTBOUND_TRUNK_KEY, &t.sip_trunk_id, t).await
    }

    pub async fn store_sip_trunk(&self, t: &pb::SipTrunkInfo) -> Result<(), Error> {
        self.store_one(SIP_TRUNK_KEY, &t.sip_trunk_id, t).await
    }

    pub async fn store_sip_dispatch_rule(&self, r: &pb::SipDispatchRuleInfo) -> Result<(), Error> {
        self.store_one(SIP_DISPATCH_RULE_KEY, &r.sip_dispatch_rule_id, r).await
    }

    pub async fn load_sip_inbound_trunk(&self, id: &str) -> Result<pb::SipInboundTrunkInfo, Error> {
        if let Some(t) = self.load_one(SIP_INBOUND_TRUNK_KEY, id).await? {
            return Ok(t);
        }
        match self.load_one::<pb::SipTrunkInfo>(SIP_TRUNK_KEY, id).await? {
            Some(t) => legacy_as_inbound(&t).ok_or_else(trunk_not_found),
            None => Err(trunk_not_found()),
        }
    }

    pub async fn load_sip_outbound_trunk(&self, id: &str) -> Result<pb::SipOutboundTrunkInfo, Error> {
        if let Some(t) = self.load_one(SIP_OUTBOUND_TRUNK_KEY, id).await? {
            return Ok(t);
        }
        match self.load_one::<pb::SipTrunkInfo>(SIP_TRUNK_KEY, id).await? {
            Some(t) => legacy_as_outbound(&t).ok_or_else(trunk_not_found),
            None => Err(trunk_not_found()),
        }
    }

    pub async fn load_sip_dispatch_rule(&self, id: &str) -> Result<pb::SipDispatchRuleInfo, Error> {
        self.load_one(SIP_DISPATCH_RULE_KEY, id).await?.ok_or_else(rule_not_found)
    }

    pub async fn delete_sip_trunk(&self, id: &str) -> Result<(), Error> {
        for k in [SIP_TRUNK_KEY, SIP_INBOUND_TRUNK_KEY, SIP_OUTBOUND_TRUNK_KEY] {
            self.redis.hdel(k, id).await.map_err(redis_err)?;
        }
        Ok(())
    }

    pub async fn delete_sip_dispatch_rule(&self, id: &str) -> Result<(), Error> {
        self.redis.hdel(SIP_DISPATCH_RULE_KEY, id).await.map_err(redis_err)
    }

    /// Every inbound trunk (legacy ones converted), sorted by id.
    pub async fn list_sip_inbound_trunks(&self, req: &pb::ListSipInboundTrunkRequest) -> Result<Vec<pb::SipInboundTrunkInfo>, Error> {
        let mut out: Vec<pb::SipInboundTrunkInfo> = self.load_all(SIP_INBOUND_TRUNK_KEY).await?;
        let legacy: Vec<pb::SipTrunkInfo> = self.load_all(SIP_TRUNK_KEY).await?;
        out.extend(legacy.iter().filter_map(legacy_as_inbound));
        out.retain(|t| {
            if !req.trunk_ids.is_empty() && !req.trunk_ids.contains(&t.sip_trunk_id) {
                return false;
            }
            if !req.numbers.is_empty() && !t.numbers.is_empty() {
                return t.numbers.iter().any(|n| {
                    req.numbers.contains(n) || {
                        let nn = normalize_number(n);
                        req.numbers.iter().any(|r| normalize_number(r) == nn)
                    }
                });
            }
            true
        });
        out.sort_by(|a, b| a.sip_trunk_id.cmp(&b.sip_trunk_id));
        Ok(out)
    }

    pub async fn list_sip_outbound_trunks(&self, req: &pb::ListSipOutboundTrunkRequest) -> Result<Vec<pb::SipOutboundTrunkInfo>, Error> {
        let mut out: Vec<pb::SipOutboundTrunkInfo> = self.load_all(SIP_OUTBOUND_TRUNK_KEY).await?;
        let legacy: Vec<pb::SipTrunkInfo> = self.load_all(SIP_TRUNK_KEY).await?;
        out.extend(legacy.iter().filter_map(legacy_as_outbound));
        out.retain(|t| {
            if !req.trunk_ids.is_empty() && !req.trunk_ids.contains(&t.sip_trunk_id) {
                return false;
            }
            if !req.numbers.is_empty() && !t.numbers.is_empty() {
                return t.numbers.iter().any(|n| req.numbers.contains(n));
            }
            true
        });
        out.sort_by(|a, b| a.sip_trunk_id.cmp(&b.sip_trunk_id));
        Ok(out)
    }

    pub async fn list_sip_trunks(&self) -> Result<Vec<pb::SipTrunkInfo>, Error> {
        let mut out: Vec<pb::SipTrunkInfo> = self.load_all(SIP_TRUNK_KEY).await?;
        let inb: Vec<pb::SipInboundTrunkInfo> = self.load_all(SIP_INBOUND_TRUNK_KEY).await?;
        let outb: Vec<pb::SipOutboundTrunkInfo> = self.load_all(SIP_OUTBOUND_TRUNK_KEY).await?;
        out.extend(inb.iter().map(inbound_as_legacy));
        out.extend(outb.iter().map(outbound_as_legacy));
        out.sort_by(|a, b| a.sip_trunk_id.cmp(&b.sip_trunk_id));
        Ok(out)
    }

    pub async fn list_sip_dispatch_rules(&self, req: &pb::ListSipDispatchRuleRequest) -> Result<Vec<pb::SipDispatchRuleInfo>, Error> {
        let mut out: Vec<pb::SipDispatchRuleInfo> = self.load_all(SIP_DISPATCH_RULE_KEY).await?;
        out.retain(|r| {
            if !req.dispatch_rule_ids.is_empty() && !req.dispatch_rule_ids.contains(&r.sip_dispatch_rule_id) {
                return false;
            }
            if !req.trunk_ids.is_empty() && !r.trunk_ids.is_empty() {
                return r.trunk_ids.iter().any(|t| req.trunk_ids.contains(t));
            }
            true
        });
        out.sort_by(|a, b| a.sip_dispatch_rule_id.cmp(&b.sip_dispatch_rule_id));
        Ok(out)
    }

    // --- IOInfo ---

    async fn match_sip_trunk(&self, trunk_id: &str, call: &rpc::SipCall) -> Result<Option<pb::SipInboundTrunkInfo>, Error> {
        if !trunk_id.is_empty()
            && let Ok(t) = self.load_sip_inbound_trunk(trunk_id).await
                && let Ok(Some(m)) = match_trunk([&t], call) {
                    return Ok(Some(m.clone()));
                }
        let called = call.to.as_ref().map(|u| u.user.clone()).unwrap_or_default();
        let trunks = self
            .list_sip_inbound_trunks(&pb::ListSipInboundTrunkRequest { numbers: vec![called], ..Default::default() })
            .await?;
        Ok(match_trunk(&trunks, call)?.cloned())
    }

    pub async fn io_sip_trunk_auth(
        &self,
        req: rpc::GetSipTrunkAuthenticationRequest,
    ) -> Result<rpc::GetSipTrunkAuthenticationResponse, Error> {
        let call = auth_call(&req);
        if !call.source_ip.is_empty() && call.source_ip.parse::<IpAddr>().is_err() {
            return Err(invalid(format!("ParseAddr({:?}): unable to parse IP", call.source_ip)));
        }
        let Some(t) = self.match_sip_trunk("", &call).await? else {
            return Ok(rpc::GetSipTrunkAuthenticationResponse::default());
        };
        Ok(rpc::GetSipTrunkAuthenticationResponse {
            sip_trunk_id: t.sip_trunk_id.clone(),
            username: t.auth_username.clone(),
            password: t.auth_password.clone(),
            realm: t.auth_realm.clone(),
            provider_info: Some(pb::ProviderInfo {
                id: t.sip_trunk_id.clone(),
                name: t.name.clone(),
                r#type: pb::ProviderType::External as i32,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    pub async fn io_evaluate_sip_dispatch(
        &self,
        req: rpc::EvaluateSipDispatchRulesRequest,
    ) -> Result<rpc::EvaluateSipDispatchRulesResponse, Error> {
        let call = eval_call(&req);
        if !call.source_ip.is_empty() && call.source_ip.parse::<IpAddr>().is_err() {
            return Err(invalid(format!("ParseAddr({:?}): unable to parse IP", call.source_ip)));
        }
        let trunk = self.match_sip_trunk(&req.sip_trunk_id, &call).await?;
        let trunk_id = trunk.as_ref().map(|t| t.sip_trunk_id.clone()).unwrap_or_default();
        let filter = pb::ListSipDispatchRuleRequest {
            trunk_ids: if trunk_id.is_empty() { Vec::new() } else { vec![trunk_id.clone()] },
            ..Default::default()
        };
        let rules = self.list_sip_dispatch_rules(&filter).await?;
        // matching reads the called/calling numbers from the SIPCall
        let mut req = req;
        #[allow(deprecated)]
        {
            req.called_number = call.to.as_ref().map(|u| u.user.clone()).unwrap_or_default();
            req.calling_number = call.from.as_ref().map(|u| u.user.clone()).unwrap_or_default();
        }
        let best = match match_dispatch_rule(trunk.as_ref(), &rules, &req) {
            Ok(r) => r,
            Err((_, true)) => {
                return Ok(rpc::EvaluateSipDispatchRulesResponse {
                    sip_trunk_id: trunk_id,
                    result: rpc::SipDispatchResult::Reject as i32,
                    ..Default::default()
                });
            }
            Err((e, false)) => return Err(e),
        };
        let mut resp = evaluate_dispatch_rule(trunk.as_ref(), best, &req)?;
        upgrade_media(&mut resp.media, resp.media_encryption);
        resp.sip_trunk_id = trunk_id;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_normalize() {
        assert_eq!(normalize_number("+1 (510) 555-0100"), "+15105550100");
        assert_eq!(normalize_number("15105550100"), "+15105550100");
        assert_eq!(normalize_number("alice"), "alice");
        assert_eq!(normalize_number(""), "");
    }

    #[test]
    fn address_masks() {
        assert!(match_addresses("203.0.113.7", "", &["203.0.113.0/24".into()]));
        assert!(!match_addresses("198.51.100.1", "", &["203.0.113.0/24".into()]));
        assert!(match_addresses("198.51.100.1", "sip.example.com", &["sip.example.com".into()]));
        assert!(parse_allowed_address("10.0.0.0/8").is_ok());
        assert!(parse_allowed_address("::ffff:1.2.3.4").is_err());
        assert!(parse_allowed_address("not an ip").is_err());
    }

    #[test]
    fn rule_conflicts_and_priority() {
        let direct = |room: &str, pin: &str| pb::SipDispatchRuleInfo {
            rule: Some(pb::SipDispatchRule {
                rule: Some(pb::sip_dispatch_rule::Rule::DispatchRuleDirect(pb::SipDispatchRuleDirect {
                    room_name: room.into(),
                    pin: pin.into(),
                })),
            }),
            ..Default::default()
        };
        assert!(validate_rules([&direct("a", ""), &direct("b", "1")]).is_ok());
        assert!(validate_rules([&direct("a", ""), &direct("b", "")]).is_err());
        assert!(higher_priority(&direct("z", "1"), &direct("a", "")));
    }

    #[test]
    fn trunk_conflicts() {
        let t = |id: &str, n: &str| pb::SipInboundTrunkInfo {
            sip_trunk_id: id.into(),
            numbers: vec![n.into()],
            ..Default::default()
        };
        assert!(validate_trunks([&t("a", "+1"), &t("b", "+2")]).is_ok());
        let e = validate_trunks([&t("a", "+1"), &t("", "1")]).unwrap_err();
        assert!(e.msg.contains("Conflicting inbound SIP Trunks"), "{}", e.msg);
    }
}
