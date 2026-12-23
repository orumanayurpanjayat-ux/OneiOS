//! `ioslog appleid`: where an Apple ID sign-in or verification stopped, with every error's full code chain, from
//! iOS's own log and the session's `xnuhost.log` together (issue #373: "no logs when the Apple ID login fails").
//!
//! iOS keeps the error codes of a sign-in in its unified log only: AuthKit's `AKAuthenticationError`, Anisette's
//! `AKAnisetteError` with the `AKUnderlyingADIErrors` code of CoreADI below it, adid's `Error A<n>` lines, AMS's
//! `AMSErrorDomain`, the keychain's `NSOSStatusErrorDomain`. The kernel adds what iOS does not log
//! (`ikernel: appleid:` lines: an IOKit service an account daemon asked for and that the kernel does not have, and
//! every exit of an account daemon). This report reads both, in the order a sign-in travels, and says which step
//! failed first, whose that step is (OneiOS's, Apple's server, or expected) and what to check next.
//!
//! `--json` writes the same report as one JSON object (`"schema": "oneios-appleid/1"`) for the OneOS app, the GUI
//! and scripts. The examples in it are cut to 400 bytes and have e-mail addresses, phone numbers and long tokens
//! replaced (`<email>`, `<phone>`, `<token>`); no password or token is ever in iOS's log lines that match here, but
//! a description can quote an account name.
//!
//! The steps, in order (docs/userland.md 4d has the evidence behind each):
//! 1. `adid`: akd reaches adid's Mach service (failed: akd's `com.apple.adid` lookups fail; ADI -45017).
//! 2. `containers`: the sandbox maps akd's and adid's system containers (failed: `no system container path`).
//! 3. `fairplay`: adid and fairplayd find a FairPlay service (failed: `ikernel: appleid: ... found no service:
//!    ...FairPlay...`; hosted: `FairPlayIOKit started in software`).
//! 4. `network`: akd and the account daemons reach Apple (failed: `NSURLErrorDomain` in those processes).
//! 5. `anisette-start`: Apple's server answers provisioning start (failed: an HTTP code other than 200).
//! 6. `anisette-end`: CoreADI ends provisioning on the device (failed: `ADIProvisioningEnd failed`, -43004).
//! 7. `keychain`: the account tokens' keys are made (failed: `ACMContextCreate failed`, -26276).
//! 8. `sign-in`: AuthKit's result (failed: `AKAuthenticationError`).
//! 9. `store-account`: the store account has a storefront (failed: AMS 7, "doesn't have a storefront").

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use crate::How;

#[cfg(test)]
#[path = "appleid_tests.rs"]
mod tests;

/// The programs of the Apple ID chain (iOS's process names; the kernel's lines cut them at 16 bytes).
const ACCOUNT_PROGRAMS: &[&str] = &[
    "akd",
    "adid",
    "accountsd",
    "appleaccountd",
    "appleidsetupd",
    "amsaccountsd",
    "fairplayd.H2",
    "fairplaydeviceidentityd",
    "fairplaydeviceid",
    "mobileactivationd",
    "mobileactivation",
    "ctkd",
    "cdpd",
    "followupd",
    "itunesstored",
    "appstored",
    "AuthKitUIService",
    "AppleIDSetupUIService",
    "AppleIDSetupUISe",
    "Preferences",
    "Setup",
    "AppStore",
];

fn is_account_program(process: &str) -> bool {
    ACCOUNT_PROGRAMS.contains(&process)
}

/// Error domains of the chain, kept from any process. Other domains (the keychain's OSStatus, the network's) are
/// kept only from an account program.
fn chain_domain(domain: &str) -> bool {
    domain.starts_with("AK")
        || domain.starts_with("AMS")
        || domain.starts_with("AA")
        || domain.starts_with("CDP")
        || domain.starts_with("ADI")
        || domain.starts_with("CoreADI")
        || domain.starts_with("com.apple.AuthKit")
        || domain.starts_with("com.apple.appleaccount")
        || domain.starts_with("com.apple.accounts")
        || domain.starts_with("MobileActivation")
        || domain.starts_with("com.apple.MobileActivation")
        || domain.starts_with("adid")
}

/// Whose a step or an error is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Whose {
    /// OneiOS's (the kernel, the runtime, the image): ours to fix.
    Ours,
    /// Apple's server decided (a refusal, a rate limit).
    Apple,
    /// Expected on the way (before the first provisioning).
    Expected,
    /// Not known yet.
    Unknown,
}

impl Whose {
    fn word(self) -> &'static str {
        match self {
            Whose::Ours => "ours",
            Whose::Apple => "Apple's server",
            Whose::Expected => "expected",
            Whose::Unknown => "not known",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Whose::Ours => "ours",
            Whose::Apple => "apple",
            Whose::Expected => "expected",
            Whose::Unknown => "unknown",
        }
    }
}

/// What a code means, from the repo's evidence (docs/userland.md 4c and 4d, docs/sapd.md) and Apple's public
/// headers (OSStatus, NSURLError). A code missing here is reported with "not mapped".
fn meaning(domain: &str, code: i64) -> (&'static str, Whose) {
    // adid's lines name their place (`adid A4`): the code means the same at every place
    let domain = if domain.starts_with("adid ") { "adid" } else { domain };
    match (domain, code) {
        ("AKUnderlyingADIErrors" | "ADI", -43004) => (
            "CoreADI could not end Anisette provisioning on the device (Apple's server had answered 200): the device's FairPlay part of ADI",
            Whose::Ours,
        ),
        ("AKUnderlyingADIErrors" | "ADI", -45017) => ("adid's Mach service could not be reached (no adid job)", Whose::Ours),
        ("AKUnderlyingADIErrors" | "ADI", -45052) | ("adid", -45052) => {
            ("adid has no provisioning file yet (expected before the first provisioning)", Whose::Expected)
        }
        ("AKUnderlyingADIErrors" | "ADI", -45059) => {
            ("no IDMS routing yet (expected before the first provisioning)", Whose::Expected)
        }
        ("AKAnisetteError", -8004) => ("Anisette provisioning failed (see the ADI code under it)", Whose::Ours),
        ("AKAnisetteError", -8025) => ("Anisette could not reach adid (seen with ADI -45017)", Whose::Ours),
        ("AKAnisetteError", -8001) => ("no Anisette data (seen with -8004 when provisioning fails)", Whose::Ours),
        ("AKAnisetteError", -8007) => ("not mapped (seen after a -8004 / -43004 pair)", Whose::Unknown),
        ("AKAuthenticationError", -7018) => {
            ("the sign-in failed (on 24B156 always with Anisette -8001/-8004 and ADI -43004)", Whose::Ours)
        }
        ("AKAuthenticationError", -7003) => ("the sign-in was cancelled", Whose::Expected),
        ("AMSErrorDomain", 2) => ("a request was encoded before the bag arrived (GUID parameter)", Whose::Unknown),
        ("AMSErrorDomain", 7) => ("account not found", Whose::Unknown),
        ("AMSErrorDomain", 12) => ("hardware information unavailable (FairPlay device info)", Whose::Ours),
        ("AMSErrorDomain", 205) => ("no storefront or no network", Whose::Unknown),
        ("NSOSStatusErrorDomain", -26276) => {
            ("a keychain reference key could not be made (Secure Enclave key, seen with ACM -5)", Whose::Ours)
        }
        ("NSOSStatusErrorDomain", -25300) => ("keychain item not found (errSecItemNotFound)", Whose::Expected),
        ("NSOSStatusErrorDomain", -25293) => ("keychain authentication failed (errSecAuthFailed)", Whose::Unknown),
        ("NSOSStatusErrorDomain", -34018) => ("missing keychain entitlement (errSecMissingEntitlement)", Whose::Ours),
        ("NSURLErrorDomain", -1001) => ("the request timed out", Whose::Unknown),
        ("NSURLErrorDomain", -1003) => ("the server's name did not resolve (DNS)", Whose::Unknown),
        ("NSURLErrorDomain", -1004) => ("could not connect to the server", Whose::Unknown),
        ("NSURLErrorDomain", -1005) => ("the network connection was lost", Whose::Unknown),
        ("NSURLErrorDomain", -1009) => ("no internet connection", Whose::Unknown),
        ("NSURLErrorDomain", -1200) => ("the TLS connection failed", Whose::Unknown),
        ("ACM", -5) => ("AppleCredentialManager has no Secure Enclave context", Whose::Ours),
        ("HTTP", 503) => ("Apple's server refused provisioning start (rate limit after a retry storm)", Whose::Apple),
        ("HTTP", 200) => ("Apple's server accepted provisioning start", Whose::Expected),
        _ => ("not mapped", Whose::Unknown),
    }
}

/// One step of the chain.
struct Step {
    name: &'static str,
    what: &'static str,
    whose: Whose,
    next: &'static str,
    ok: Vec<Regex>,
    fail: Vec<Regex>,
    /// Failure lines count only from these processes (empty: any).
    fail_from: &'static [&'static str],
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("a fixed pattern")
}

fn steps() -> Vec<Step> {
    vec![
        Step {
            name: "adid",
            what: "akd reaches adid's Mach service",
            whose: Whose::Ours,
            next: "the guest's launchd cache must keep the stock com.apple.adid job (phone ikernel sync-v54, docs/userland.md 'Native iPhone storefront jobs')",
            ok: vec![re(r"Successfully spawned adid")],
            fail: vec![
                re(r"(?i)lookup.{0,80}com\.apple\.adid.{0,40}(fail|error)"),
                re(r"(?i)com\.apple\.adid.{0,40}(lookup failed|error 3\b)"),
                re(r"AKUnderlyingADIErrors Code=-45017"),
            ],
            fail_from: &[],
        },
        Step {
            name: "containers",
            what: "the sandbox maps akd's and adid's system containers",
            whose: Whose::Ours,
            next: "boot with oneios-container-fix=1 (hosted) and check containermanagerd's container_map calls",
            ok: vec![],
            fail: vec![re(
                r#"no system container path found for ID "com\.apple\.(akd|adid|appstored|itunesstored|mobileactivationd)""#,
            )],
            fail_from: &[],
        },
        Step {
            name: "fairplay",
            what: "adid and fairplayd find a FairPlay service",
            whose: Whose::Ours,
            next: "native iKernel has no FairPlayIOKit driver: adid's provisioning has no device side (hosted XNU has the 0118 software bridge)",
            ok: vec![re(r"FairPlayIOKit started in software"), re(r"oneios-fairplay: selector 100 .*: 0x0\b")],
            fail: vec![re(r"ikernel: appleid: \S+\[\d+\] IOKit lookup failed: no service: .*FairPlay")],
            fail_from: &[],
        },
        Step {
            name: "network",
            what: "akd and the account daemons reach Apple",
            whose: Whose::Unknown,
            next: "check Wi-Fi and DNS first (phone wifi, the session's wifi: lines)",
            ok: vec![],
            fail: vec![re(r"Error Domain=NSURLErrorDomain Code=-1\d{3}\b")],
            fail_from: &["akd", "appleaccountd", "appleidsetupd", "accountsd", "amsaccountsd"],
        },
        Step {
            name: "anisette-start",
            what: "Apple's server answers Anisette provisioning start",
            whose: Whose::Apple,
            next: "a 503 follows a storm of retries: stop the session for a while, then sign in once",
            ok: vec![re(r"ADIProvisioningStart succeeded"), re(r"Start provisioning response code: 200\b")],
            fail: vec![
                re(r"Start provisioning response code: ([013-9]\d\d|2(0[1-9]|[1-9]\d))\b"),
                re(r"No response body for start provisioning request"),
                re(r"ADIProvisioningStart failed"),
            ],
            fail_from: &[],
        },
        Step {
            name: "anisette-end",
            what: "CoreADI ends Anisette provisioning on the device",
            whose: Whose::Ours,
            next: "the device side of ADI needs FairPlay's provisioning operations (adid's FairPlayIOKit calls); see the fairplay step",
            ok: vec![re(r"ADIProvisioningEnd succeeded")],
            fail: vec![re(r"ADIProvisioningEnd failed"), re(r"No Anisette for you today")],
            fail_from: &[],
        },
        Step {
            name: "keychain",
            what: "the account tokens' keychain keys are made",
            whose: Whose::Ours,
            next: "ctkd's ACM context needs the Secure Enclave; the hosted Apple ID shim downgrades akd's passcode-bound writes",
            ok: vec![],
            fail: vec![re(r"ACMContextCreate failed"), re(r"NSOSStatusErrorDomain Code=-26276\b")],
            fail_from: &[],
        },
        Step {
            name: "sign-in",
            what: "AuthKit's sign-in result",
            whose: Whose::Unknown,
            next: "read the error chain under it: the first failed step above is the cause",
            ok: vec![],
            fail: vec![re(r"Error Domain=AKAuthenticationError\b"), re(r"\bAKAuthenticationError Code=")],
            fail_from: &[],
        },
        Step {
            name: "store-account",
            what: "the store account has a storefront",
            whose: Whose::Unknown,
            next: "sign in first; the store account follows the Apple ID",
            ok: vec![],
            fail: vec![re(r"AMSErrorDomain Code=7\b"), re(r"doesn't have a storefront")],
            fail_from: &[],
        },
    ]
}

#[derive(Default, Clone)]
struct Seen {
    ok: usize,
    failed: usize,
    first_fail: Option<f64>,
    last_fail: Option<f64>,
    example: Option<String>,
}

#[derive(Default)]
struct ErrorRec {
    chain: Vec<(String, i64)>,
    count: usize,
    first: Option<f64>,
    last: Option<f64>,
    processes: BTreeMap<String, usize>,
    example: String,
}

/// The counter: one per report.
pub struct Scan {
    steps: Vec<Step>,
    seen: Vec<Seen>,
    errors: BTreeMap<String, ErrorRec>,
    kernel: Vec<String>,
    entries: usize,
    chain_entries: usize,
    ns_error: Regex,
    bare_error: Regex,
    adi_error: Regex,
    adid_error: Regex,
    http: Regex,
    acm: Regex,
    kernel_line: Regex,
    redact: [(Regex, &'static str); 3],
}

/// A time for the report: None for a line with no wall time (xnuhost.log's).
fn when(time: Option<f64>) -> String {
    time.map(crate::time_text).unwrap_or_else(|| "-".to_string())
}

impl Scan {
    pub fn new() -> Scan {
        let steps = steps();
        Scan {
            seen: vec![Seen::default(); steps.len()],
            steps,
            errors: BTreeMap::new(),
            kernel: Vec::new(),
            entries: 0,
            chain_entries: 0,
            ns_error: re(r#"Error Domain=([A-Za-z][A-Za-z0-9_.]*) Code=(-?\d+)"#),
            bare_error: re(r"\b(AK[A-Za-z]+(?:Error|Errors)|AMSErrorDomain) Code=(-?\d+)"),
            adi_error: re(
                r"ADI(?:ProvisioningStart|ProvisioningEnd|GetIDMSRouting|OTPRequest|SynchronizeTrigger)\w* failed[.!]? Error: (-?\d+)",
            ),
            adid_error: re(r"\bError (A\d+): (-?\d+)\b"),
            http: re(r"(Start|End) provisioning response code: (\d{3})\b"),
            acm: re(r"ACMContextCreate failed: (-?\d+)"),
            kernel_line: re(r"ikernel: appleid: (\S+)\[(\d+)\] (.*)$"),
            redact: [
                (re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"), "<email>"),
                (re(r"\+?\d[\d ()-]{8,}\d"), "<phone>"),
                (re(r"[A-Za-z0-9+/=_-]{32,}"), "<token>"),
            ],
        }
    }

    fn clean(&self, text: &str) -> String {
        let mut out = text.lines().next().unwrap_or_default().to_string();
        for (pattern, with) in &self.redact {
            out = pattern.replace_all(&out, *with).into_owned();
        }
        if out.len() > 400 {
            let mut cut = 400;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("...");
        }
        out
    }

    fn error(&mut self, chain: Vec<(String, i64)>, time: Option<f64>, process: &str, raw: &str) {
        if chain.is_empty() {
            return;
        }
        let key = chain.iter().map(|(d, c)| format!("{d} {c}")).collect::<Vec<_>>().join(" < ");
        let example = if self.errors.contains_key(&key) { String::new() } else { self.clean(raw) };
        let rec = self.errors.entry(key).or_default();
        if rec.chain.is_empty() {
            rec.chain = chain;
            rec.example = example;
        }
        rec.count += 1;
        if let Some(t) = time {
            rec.first = Some(rec.first.map_or(t, |f| f.min(t)));
            rec.last = Some(rec.last.map_or(t, |l| l.max(t)));
        }
        *rec.processes.entry(process.to_string()).or_default() += 1;
    }

    /// One log entry: its time (None: no wall time), its process, its message (and the line as written).
    pub fn add(&mut self, time: Option<f64>, process: &str, message: &str, raw: &str) {
        self.entries += 1;
        let mut process = process.to_string();
        let mut hit = false;
        if let Some(c) = self.kernel_line.captures(message) {
            process = c[1].to_string();
            self.kernel.push(format!("{}[{}] {}", &c[1], &c[2], self.clean(&c[3])));
            hit = true;
        }
        let account = is_account_program(&process);
        for (i, step) in self.steps.iter().enumerate() {
            if step.ok.iter().any(|r| r.is_match(message)) {
                self.seen[i].ok += 1;
                hit = true;
            }
            let from_ok = step.fail_from.is_empty() || step.fail_from.contains(&process.as_str());
            if from_ok && step.fail.iter().any(|r| r.is_match(message)) {
                let s = &mut self.seen[i];
                s.failed += 1;
                if let Some(t) = time {
                    s.first_fail = Some(s.first_fail.map_or(t, |f| f.min(t)));
                    s.last_fail = Some(s.last_fail.map_or(t, |l| l.max(t)));
                }
                if s.example.is_none() {
                    let example = self.clean(raw);
                    self.seen[i].example = Some(example);
                }
                hit = true;
            }
        }
        // The error chain: every `Error Domain=D Code=C` in the message, outermost first (NSUnderlyingError nests
        // the cause after its effect), then the bare `D Code=C` forms the line has besides.
        let mut chain: Vec<(String, i64)> = Vec::new();
        for c in self.ns_error.captures_iter(message) {
            let domain = c[1].to_string();
            if let Ok(code) = c[2].parse() {
                if chain_domain(&domain) || account {
                    chain.push((domain, code));
                }
            }
        }
        for c in self.bare_error.captures_iter(message) {
            let domain = c[1].to_string();
            if let Ok(code) = c[2].parse::<i64>() {
                if !chain.iter().any(|(d, k)| *d == domain && *k == code) {
                    chain.push((domain, code));
                }
            }
        }
        if let Some(c) = self.adi_error.captures(message) {
            if let Ok(code) = c[1].parse::<i64>() {
                chain.push(("ADI".to_string(), code));
            }
        }
        if let Some(c) = self.acm.captures(message) {
            if let Ok(code) = c[1].parse::<i64>() {
                chain.push(("ACM".to_string(), code));
            }
        }
        if process == "adid" {
            if let Some(c) = self.adid_error.captures(message) {
                // adid's codes are unsigned 32-bit numbers of a negative OSStatus (4294922244 = -45052).
                if let Ok(code) = c[2].parse::<i64>() {
                    let code =
                        if code > i64::from(i32::MAX) && code <= i64::from(u32::MAX) { code - (1 << 32) } else { code };
                    chain.push((format!("adid {}", &c[1]), code));
                }
            }
        }
        if let Some(c) = self.http.captures(message) {
            if &c[2] != "200" {
                if let Ok(code) = c[2].parse::<i64>() {
                    chain.push(("HTTP".to_string(), code));
                }
            }
        }
        if !chain.is_empty() {
            hit = true;
            self.error(chain, time, &process, raw);
        }
        if hit {
            self.chain_entries += 1;
        }
    }

    /// The first step that failed, in the order a sign-in travels.
    fn stopped(&self) -> Option<usize> {
        // A step that failed and never succeeded is a stop; a step that failed but also succeeded (a retry that
        // worked, a 503 among 200s) is reported but is not where the sign-in stopped, unless nothing else failed.
        let hard = (0..self.steps.len()).find(|&i| self.seen[i].failed > 0 && self.seen[i].ok == 0);
        hard.or_else(|| (0..self.steps.len()).find(|&i| self.seen[i].failed > 0))
    }

    fn state(&self, i: usize) -> &'static str {
        match (self.seen[i].ok, self.seen[i].failed) {
            (0, 0) => "not seen",
            (_, 0) => "ok",
            (0, _) => "failed",
            _ => "failed, also ok",
        }
    }

    fn sorted_errors(&self) -> Vec<(&String, &ErrorRec)> {
        let mut errors: Vec<_> = self.errors.iter().collect();
        errors.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(b.0)));
        errors
    }

    pub fn text(&self, sources: &str, detail: bool) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Apple ID chain: {sources}: {} entries read, {} of the Apple ID chain\n",
            self.entries, self.chain_entries
        ));
        match self.stopped() {
            Some(i) => {
                let step = &self.steps[i];
                out.push_str(&format!(
                    "stopped at: {} ({}): failed {} times [{}]\n",
                    step.name,
                    step.what,
                    self.seen[i].failed,
                    step.whose.word()
                ));
                out.push_str(&format!("next: {}\n", step.next));
            }
            None if self.chain_entries == 0 => out.push_str(
                "stopped at: nothing of the Apple ID chain in these logs: sign in once (Settings > Sign in), then pull the log (oneios-tool phone pull-log)\n",
            ),
            None => out.push_str("stopped at: no step failed in these logs\n"),
        }
        out.push_str("steps:\n");
        for (i, step) in self.steps.iter().enumerate() {
            let s = &self.seen[i];
            out.push_str(&format!("  {:<15} {:<16} ok {:>4}  failed {:>4}", step.name, self.state(i), s.ok, s.failed));
            if s.failed > 0 {
                out.push_str(&format!("  first {}  last {}", when(s.first_fail), when(s.last_fail)));
            }
            out.push('\n');
            if detail {
                if let Some(e) = &s.example {
                    out.push_str(&format!("      e.g. {e}\n"));
                }
            }
        }
        let errors = self.sorted_errors();
        if !errors.is_empty() {
            out.push_str("errors (outermost first, then the cause under it):\n");
            for (key, rec) in errors {
                let (cause, whose) =
                    rec.chain.last().map(|(d, c)| meaning(d, *c)).unwrap_or(("not mapped", Whose::Unknown));
                let processes = rec.processes.iter().map(|(p, n)| format!("{p} {n}")).collect::<Vec<_>>().join(", ");
                out.push_str(&format!("  {:>5}x {key}: {cause} [{}] ({processes})", rec.count, whose.word()));
                if rec.first.is_some() {
                    out.push_str(&format!("  first {}  last {}", when(rec.first), when(rec.last)));
                }
                out.push('\n');
                if detail {
                    for (d, c) in &rec.chain {
                        let (m, w) = meaning(d, *c);
                        out.push_str(&format!("      {d} {c}: {m} [{}]\n", w.word()));
                    }
                    if !rec.example.is_empty() {
                        out.push_str(&format!("      e.g. {}\n", rec.example));
                    }
                }
            }
        }
        if !self.kernel.is_empty() {
            out.push_str(&format!("kernel (ikernel: appleid:, {} lines):\n", self.kernel.len()));
            let shown = if detail { self.kernel.len() } else { self.kernel.len().min(10) };
            for line in &self.kernel[..shown] {
                out.push_str(&format!("  {line}\n"));
            }
            if shown < self.kernel.len() {
                out.push_str(&format!("  ... {} more (--detail)\n", self.kernel.len() - shown));
            }
        }
        out
    }

    pub fn json(&self, sources: &[String]) -> Value {
        let stopped = self.stopped().map(|i| {
            let step = &self.steps[i];
            json!({ "step": step.name, "what": step.what, "whose": step.whose.key(), "failed": self.seen[i].failed, "next": step.next })
        });
        let steps: Vec<Value> = self
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                let s = &self.seen[i];
                json!({
                    "step": step.name,
                    "what": step.what,
                    "state": self.state(i),
                    "ok": s.ok,
                    "failed": s.failed,
                    "first_failed": s.first_fail.map(crate::time_text),
                    "last_failed": s.last_fail.map(crate::time_text),
                    "whose": step.whose.key(),
                    "example": s.example,
                })
            })
            .collect();
        let errors: Vec<Value> = self
            .sorted_errors()
            .into_iter()
            .map(|(key, rec)| {
                let chain: Vec<Value> = rec
                    .chain
                    .iter()
                    .map(|(d, c)| {
                        let (m, w) = meaning(d, *c);
                        json!({ "domain": d, "code": c, "meaning": m, "whose": w.key() })
                    })
                    .collect();
                json!({
                    "key": key,
                    "count": rec.count,
                    "first": rec.first.map(crate::time_text),
                    "last": rec.last.map(crate::time_text),
                    "processes": rec.processes,
                    "chain": chain,
                    "example": rec.example,
                })
            })
            .collect();
        json!({
            "schema": "oneios-appleid/1",
            "sources": sources,
            "entries": self.entries,
            "chain_entries": self.chain_entries,
            "stopped": stopped,
            "steps": steps,
            "errors": errors,
            "kernel": self.kernel,
        })
    }
}

impl Default for Scan {
    fn default() -> Self {
        Scan::new()
    }
}

/// Read one source into `scan`: `ioslog show`'s text, a plain text log (xnuhost.log: every line is a message of
/// the kernel), or a Data store image / .logarchive / folder (one boot: `last`, `all` or a UUID's start).
pub fn read_into(scan: &mut Scan, source: &str, how: &How, boot: &str) -> Result<()> {
    if crate::health::is_text(source) {
        let file = std::fs::File::open(source).with_context(|| source.to_string())?;
        return crate::health::each_text_entry(
            BufReader::with_capacity(1 << 20, file),
            |time, process, message, raw| scan.add(Some(time), process, message, raw),
        );
    }
    let plain = std::path::Path::new(source).is_file() && is_plain_text(source);
    if plain {
        let file = std::fs::File::open(source).with_context(|| source.to_string())?;
        for line in BufReader::with_capacity(1 << 20, file).lines() {
            let line = match line {
                Ok(line) => line,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => continue,
                Err(e) => return Err(e).with_context(|| source.to_string()),
            };
            scan.add(None, "kernel", &line, &line);
        }
        return Ok(());
    }
    let log = crate::open_source(source, how)?;
    let boot = crate::pick_boot(&log, boot)?;
    crate::visit(&log, false, |entry| {
        if boot.is_some_and(|b| b != entry.boot_uuid) {
            return;
        }
        let message = entry.message();
        let process = crate::base_name(entry.process.unwrap_or("?")).to_string();
        let raw = crate::text_line(&entry);
        scan.add(Some(entry.time), &process, &message, &raw);
    })?;
    Ok(())
}

/// The report of `sources` (each read as `read_into` does, its last boot) with its details, and its JSON.
pub fn report(sources: &[String]) -> Result<(String, Value)> {
    let mut scan = Scan::new();
    for source in sources {
        read_into(&mut scan, source, &How::default(), "last")?;
    }
    Ok((scan.text(&sources.join(" + "), true), scan.json(sources)))
}

/// The `stopped at` line of a report's text.
pub fn stopped_line(text: &str) -> &str {
    text.lines().nth(1).unwrap_or_default()
}

/// For `phone pull-log`: the report of a pulled text (and the session's xnuhost.log beside it, when given),
/// written with its details to `out` and as JSON to `json_out`; returns the `stopped at` line.
pub fn write(sources: &[String], out: &std::path::Path, json_out: &std::path::Path) -> Result<String> {
    let (text, json) = report(sources)?;
    std::fs::write(out, &text).with_context(|| out.display().to_string())?;
    std::fs::write(json_out, serde_json::to_string_pretty(&json)? + "\n")
        .with_context(|| json_out.display().to_string())?;
    Ok(stopped_line(&text).to_string())
}

#[derive(clap::Args)]
pub struct Args {
    /// Logs to read together: `ioslog show`'s text (phone pull-log's ioslog.txt, the live session/ioslog.log), the
    /// session's xnuhost.log (its `ikernel: appleid:` lines), a Data store image, a .logarchive or a folder.
    /// Without one: STAGE/data/data.img, the staged Data store (the form for the phone itself)
    sources: Vec<String>,
    #[command(flatten)]
    how: How,
    /// The boot of an image or archive: last (default), all, or the start of a boot UUID
    #[arg(long, default_value = "last")]
    boot: String,
    /// Each step's first failing line, each error's codes one by one with their meaning, every kernel line
    #[arg(long)]
    detail: bool,
    /// Print the report as one JSON object (schema oneios-appleid/1) instead of text
    #[arg(long)]
    json: bool,
    /// Also write the report with its details to FILE (and FILE's JSON beside it, FILE.json)
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Without SOURCE: the stage whose data/data.img is read
    #[arg(long, value_name = "DIR", default_value = "/data/local/tmp/oneios")]
    stage: String,
}

pub(crate) fn run(args: Args) -> Result<()> {
    let sources = if args.sources.is_empty() { vec![crate::health::staged(&args.stage)?] } else { args.sources };
    let mut scan = Scan::new();
    for source in &sources {
        read_into(&mut scan, source, &args.how, &args.boot)?;
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&scan.json(&sources))?);
    } else {
        print!("{}", scan.text(&sources.join(" + "), args.detail));
    }
    if let Some(path) = &args.output {
        std::fs::write(path, scan.text(&sources.join(" + "), true)).with_context(|| path.display().to_string())?;
        let mut json_path = path.clone().into_os_string();
        json_path.push(".json");
        std::fs::write(&json_path, serde_json::to_string_pretty(&scan.json(&sources))? + "\n")
            .with_context(|| PathBuf::from(&json_path).display().to_string())?;
        eprintln!("ioslog: the Apple ID report is in {} and {}", path.display(), PathBuf::from(json_path).display());
    }
    Ok(())
}

/// True for a text file that is not `ioslog show`'s (xnuhost.log): its first 4 KiB are UTF-8 with no NUL. An
/// APFS image or a tracev3 file is not.
fn is_plain_text(path: &str) -> bool {
    use std::io::Read;
    let mut start = Vec::new();
    if std::fs::File::open(path).and_then(|f| f.take(4096).read_to_end(&mut start)).is_err() || start.is_empty() {
        return false;
    }
    if start.contains(&0) {
        return false;
    }
    // a cut at 4096 may split a character: drop up to 3 bytes of the end
    (0..4).any(|cut| start.len() >= cut && std::str::from_utf8(&start[..start.len() - cut]).is_ok())
}
