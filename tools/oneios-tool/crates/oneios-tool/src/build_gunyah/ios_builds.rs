// SPDX-License-Identifier: Apache-2.0
//! The iOS builds the Gunyah guest runs: one native kernel seed, IPSW profile and GPU boot add-on each. A kernel and an
//! add-on go with the images of their own build only.

/// One iOS build of the Gunyah guest. The device is iPhone18,2 for all of them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IosBuild {
    pub id: &'static str,
    pub version: &'static str,
    /// kernel/unixnu/profiles/os/NAME, and the `profile` of a kernel's build record.
    pub os_profile: &'static str,
    /// lib/profiles/NAME in the runtime package.
    pub ipsw_profile: &'static str,
    /// In the guest kit: the kernel links with this build's kexts, its audit clean. Else only `--build ID` makes it.
    pub kit: bool,
}

/// Newest first: a phone without an iOS image gets the first one the runtime has a kernel for.
pub(crate) const BUILDS: [IosBuild; 3] = [
    IosBuild {
        id: "24C69",
        version: "27.3",
        os_profile: "ios-27.3-24C69",
        ipsw_profile: "ios-27.3-iPhone18-2.toml",
        kit: true,
    },
    IosBuild {
        id: "24B156",
        version: "27.2.1",
        os_profile: "ios-27.2.1-24B156",
        ipsw_profile: "ios-27.2.1-iPhone18-2.toml",
        kit: true,
    },
    IosBuild {
        id: "24A446",
        version: "27.0.1",
        os_profile: "ios-27.0.1-24A446",
        ipsw_profile: "ios-27.0.1-iPhone18-2.toml",
        kit: true,
    },
];

/// The newest build of the kit.
pub(crate) fn default_build() -> &'static IosBuild {
    BUILDS.iter().find(|b| b.kit).expect("the kit has a build")
}

pub(crate) fn ios_build(id: &str) -> Option<&'static IosBuild> {
    BUILDS.iter().find(|b| b.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn every_build_has_its_profiles_and_link_records() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        for b in &BUILDS {
            let os =
                std::fs::read_to_string(root.join("kernel/unixnu/profiles/os").join(b.os_profile).join("profile.toml"));
            assert!(os.unwrap().contains(&format!("build = \"{}\"", b.id)), "{}", b.id);
            // runtime/package.sh writes the comma of the device name as a hyphen.
            let ipsw = root.join("profiles").join(b.ipsw_profile.replace("iPhone18-2", "iPhone18,2"));
            let os = oneios_image::profile_os(ipsw.to_str().unwrap()).unwrap();
            assert_eq!((os.build.as_str(), os.device.as_str()), (b.id, "iPhone18,2"));
            // (the matcher's fixtures are a source scripts/setup/get-references.sh fetches: not in every checkout)
            if root.join("external/XnuPrelink/fixtures").is_dir() {
                assert!(oneios_phone::kb::sources(&root, b.id).is_ok_and(|s| s.len() > 6), "{}: kb", b.id);
            }
        }
    }
}
