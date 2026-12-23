//! OneiOS-owned build orchestration for `UniXNU/NativeMetal` (`NativeAdrenoMetalV2`):
//! standalone native Metal -> Adreno 740/750 driver (`AIR -> NIR -> IR3` + direct PM4) with zero
//! `metal2vulkan`, Turnip/Vulkan, or `libLLVM` runtime linkage.
//!
//! Only Mesa's pinned upstream Meson build (for the 11 static NIR/IR3 compiler archives) remains
//! external; staging, patch application, cross-compilation, arm64e PAC rewriting, signing,
//! verification, build recording, and NGPUADD2 addon packing all live here in Rust.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use oneios_common::job;
use oneios_ios::{macho::MachO, metal, pac};
use rayon::prelude::*;

use super::metal_build::{BuildOptions, Component};
use super::{build_jobs, checked, output_checked, output_text, IosEnv, Result};

const PM4_SOURCES: &[&str] =
    &["ib_writer.cpp", "emitter.cpp", "sysmem_3d.cpp", "gmem_a740.cpp", "ubwc_a740.cpp", "descriptors_a740.cpp"];

const AIR_SOURCES: &[&str] = &[
    "mtlb_parser.cpp",
    "bitcode_reader.cpp",
    "air_metadata.cpp",
    "air_to_nir.cpp",
    "ir3_pipeline.cpp",
    "air_to_nir_cabi.cpp",
    "air_cache.cpp",
];

const MESA_LIBS: &[&str] = &[
    "src/freedreno/ir3/libfreedreno_ir3.a",
    "src/freedreno/isa/libir3encode.a",
    "src/freedreno/isa/libir3decode.a",
    "src/freedreno/common/libfreedreno_common.a",
    "src/compiler/nir/libnir.a",
    "src/compiler/isaspec/libisaspec.a",
    "src/compiler/libcompiler.a",
    "src/util/libmesa_util.a",
    "src/c11/impl/libmesa_util_c11.a",
    "src/util/libmesa_util_simd.a",
    "src/util/blake3/libblake3.a",
];

const PAC_RENAMES: &[(&str, &str)] = &[
    ("_pthread_create", "_nmb_pac_pthread_create"),
    ("__tlv_atexit", "_nmb_pac_tlv_atexit"),
    ("_atexit", "_nmb_pac_atexit"),
    ("___cxa_atexit", "_nmb_pac_cxa_atexit"),
    ("__dyld_register_func_for_add_image", "_nmb_pac_dyld_register_func_for_add_image"),
    ("__Unwind_Backtrace", "_nmb_pac_Unwind_Backtrace"),
    ("_dlsym", "_nmb_pac_dlsym"),
];

const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>NativeAdrenoMetal</string>
	<key>CFBundleIdentifier</key>
	<string>org.blu-sharky.NativeAdrenoMetal</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>NativeAdrenoMetal</string>
	<key>CFBundlePackageType</key>
	<string>BNDL</string>
	<key>CFBundleShortVersionString</key>
	<string>2.0</string>
	<key>CFBundleVersion</key>
	<string>1</string>
	<key>MinimumOSVersion</key>
	<string>27.0</string>
	<key>NSPrincipalClass</key>
	<string>NativeAdrenoMetalDevice</string>
</dict>
</plist>
"#;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum NativeMetalAction {
    Source,
    Test,
}

struct NativeMetalBuild<'a> {
    root: &'a Path,
    patches_dir: PathBuf,
    hooks: PathBuf,
    target: &'a str,
    work: PathBuf,
    src: PathBuf,
    mesa_src: PathBuf,
    mesa_build: PathBuf,
    external: PathBuf,
    out: &'a Path,
    ios: IosEnv,
    ar: PathBuf,
    objcopy: PathBuf,
    jobs: usize,
}

impl<'a> NativeMetalBuild<'a> {
    fn new(root: &'a Path, options: &BuildOptions<'a>) -> Result<Self> {
        let here = root.join("userland/metal");
        let hooks = here.join(format!("hooks/{}.json", options.target.replace(' ', "-")));
        let work = options.work.clone().unwrap_or_else(|| root.join("out/nativemetal"));
        fs::create_dir_all(&work)?;
        let work = work.canonicalize()?;
        let external = match &options.external {
            Some(path) => path.canonicalize()?,
            None => root.join("external"),
        };
        let ios = IosEnv::load(root)?;
        let ar = find_llvm_tool(&ios, "llvm-ar", "ar")?;
        let objcopy = find_llvm_tool(&ios, "llvm-objcopy", "llvm-objcopy")?;
        Ok(Self {
            root,
            patches_dir: here.join("nativemetal/patches"),
            hooks,
            target: options.target,
            src: work.join("src"),
            mesa_src: external.join("mesa-unixnu"),
            mesa_build: work.join("mesa-ios27"),
            work,
            external,
            out: options.out,
            ios,
            ar,
            objcopy,
            jobs: build_jobs(),
        })
    }

    fn ios_clang(&self) -> PathBuf {
        self.ios.dir.join("ios-clang")
    }

    fn ios_clangxx(&self) -> PathBuf {
        self.ios.dir.join("ios-clang++")
    }

    fn stage(&self) -> Result<()> {
        job::step("NativeMetal stage");
        if !self.hooks.is_file() {
            return Err(format!(
                "nativemetal: no {}: shared-cache addresses are unknown for {}",
                self.hooks.display(),
                self.target
            )
            .into());
        }
        let upstream = self.external.join("UniXNU-NativeMetal");
        if !upstream.is_dir() {
            return Err(
                "nativemetal: no external/UniXNU-NativeMetal (run scripts/setup/get-references.sh UniXNU-NativeMetal)"
                    .into(),
            );
        }
        if !self.mesa_src.is_dir() {
            return Err("nativemetal: no external/mesa-unixnu (run scripts/setup/get-references.sh mesa-unixnu)".into());
        }

        stage_source_tree(&upstream, &self.patches_dir, &self.work, &self.src)?;

        let hooks_header = metal::hooks_header(&self.hooks)?;
        let header_path = self.work.join("OneiOSHooksTarget.h");
        if fs::read_to_string(&header_path).ok().as_deref() != Some(hooks_header.as_str()) {
            fs::write(&header_path, hooks_header)?;
        }
        Ok(())
    }

    fn mesa_cross_file_content(&self) -> Result<String> {
        let clang = self.ios_clang();
        let clangxx = self.ios_clangxx();
        let strip = self.ios.cctools.join("strip");
        let strip_str = if strip.is_file() { strip.to_string_lossy().into_owned() } else { "strip".into() };
        Ok(format!(
            "[binaries]\n\
             c = '{}'\n\
             cpp = '{}'\n\
             objc = '{}'\n\
             objcpp = '{}'\n\
             ar = '{}'\n\
             strip = '{}'\n\
             pkg-config = 'false'\n\
             \n\
             [built-in options]\n\
             c_args = ['-D_DARWIN_C_SOURCE', '-DHAVE_FUNC_ATTRIBUTE_PACKED=1', '-DNDEBUG', '-Wno-error']\n\
             cpp_args = ['-D_DARWIN_C_SOURCE', '-DHAVE_FUNC_ATTRIBUTE_PACKED=1', '-DNDEBUG', '-Wno-error']\n\
             objc_args = ['-D_DARWIN_C_SOURCE', '-DNDEBUG']\n\
             \n\
             [host_machine]\n\
             system = 'darwin'\n\
             cpu_family = 'aarch64'\n\
             cpu = 'arm64e'\n\
             endian = 'little'\n",
            clang.display(),
            clangxx.display(),
            clang.display(),
            clangxx.display(),
            self.ar.display(),
            strip_str,
        ))
    }

    fn mesa_compiler_libs(&self, jobs: usize) -> Result<()> {
        job::step("NativeMetal Mesa IR3 compiler libs");
        let cross_file = self.work.join("mesa-ios27.cross");
        let cross_content = self.mesa_cross_file_content()?;
        let mesa_rev = output_text(
            Command::new("git").arg("-C").arg(&self.mesa_src).args(["rev-parse", "HEAD"]),
            "mesa-unixnu revision",
        )?;
        let meson_args = [
            "-Dbuildtype=release",
            "-Dvulkan-drivers=freedreno",
            "-Dfreedreno-kmds=kgsl",
            "-Dgallium-drivers=",
            "-Dtools=",
            "-Dplatforms=",
            "-Dglx=disabled",
            "-Degl=disabled",
            "-Dgles1=disabled",
            "-Dgles2=disabled",
            "-Dopengl=false",
            "-Dllvm=disabled",
            "-Dzstd=disabled",
            "-Dxmlconfig=disabled",
            "-Dbuild-tests=false",
            "-Dvideo-codecs=",
            "-Dperfetto=false",
            "-Dlibunwind=disabled",
            "-Dvalgrind=disabled",
        ];
        let stamp_path = self.mesa_build.join(".oneios-mesa-inputs");
        let wanted_stamp = format!("{mesa_rev}\n{}\n{cross_content}", meson_args.join(" "));
        let needs_setup = !self.mesa_build.join("build.ninja").is_file()
            || fs::read_to_string(&stamp_path).ok().as_deref() != Some(wanted_stamp.as_str());

        fs::write(&cross_file, &cross_content)?;
        if needs_setup {
            if self.mesa_build.exists() {
                fs::remove_dir_all(&self.mesa_build)?;
            }
            let mut setup = Command::new("meson");
            setup
                .arg("setup")
                .arg(&self.mesa_build)
                .arg(&self.mesa_src)
                .arg("--cross-file")
                .arg(&cross_file)
                .args(meson_args);
            self.ios.apply(&mut setup);
            if self.ios.host != "Darwin" {
                setup.env("SDKROOT", &self.ios.sdk);
            }
            checked(&mut setup, "meson setup mesa-unixnu compiler libs")?;
            fs::write(&stamp_path, &wanted_stamp)?;
        }

        let mut ninja = Command::new("ninja");
        ninja.arg("-C").arg(&self.mesa_build).arg(format!("-j{jobs}"));
        for lib in MESA_LIBS {
            ninja.arg(lib);
        }
        self.ios.apply(&mut ninja);
        if self.ios.host != "Darwin" {
            ninja.env("SDKROOT", &self.ios.sdk);
        }
        checked(&mut ninja, "ninja mesa-unixnu compiler libs")?;
        Ok(())
    }

    fn rust_ffi(&self, jobs: usize) -> Result<PathBuf> {
        job::step("NativeMetal Rust FFI (arm64e-apple-ios)");
        let target_dir = self.work.join("cargo-target");
        let mut cargo = Command::new("cargo");
        cargo
            .current_dir(&self.src)
            .env("CARGO_TARGET_DIR", &target_dir)
            .env("CC_arm64e_apple_ios", self.ios_clang())
            .env("CXX_arm64e_apple_ios", self.ios_clangxx())
            .env("AR_arm64e_apple_ios", &self.ar)
            .env("CARGO_TARGET_ARM64E_APPLE_IOS_LINKER", self.ios_clang())
            .env("IPHONEOS_DEPLOYMENT_TARGET", "27.0")
            .env("RUSTC_BOOTSTRAP", "1")
            .args([
                "build",
                "--release",
                "--lib",
                "-p",
                "native-metal-v2-ffi",
                "-Z",
                "build-std=std,panic_unwind",
                "--target",
                "arm64e-apple-ios",
                "--jobs",
            ])
            .arg(jobs.to_string());
        self.ios.apply(&mut cargo);
        if self.ios.host != "Darwin" {
            cargo.env("SDKROOT", &self.ios.sdk);
        }
        checked(&mut cargo, "build native-metal-v2-ffi (arm64e-apple-ios)")?;

        let raw_lib = target_dir.join("arm64e-apple-ios/release/libnative_metal_v2_ffi.a");
        let pac_lib = self.work.join("libnative_metal_v2_ffi_pac.a");
        let mut objcopy = Command::new(&self.objcopy);
        for (from, to) in PAC_RENAMES {
            objcopy.arg(format!("--redefine-sym={from}={to}"));
        }
        objcopy.arg(&raw_lib).arg(&pac_lib);
        checked(&mut objcopy, "redefine PAC callback symbols in libnative_metal_v2_ffi.a")?;
        Ok(pac_lib)
    }

    fn plugin(&self, jobs: usize) -> Result<()> {
        job::step("NativeMetal bundle (C++/ObjC++/link/PAC/sign)");
        let pac_lib = self.work.join("libnative_metal_v2_ffi_pac.a");
        if !pac_lib.is_file() {
            return Err(format!("nativemetal: missing {}: build Rust FFI first", pac_lib.display()).into());
        }
        for lib in MESA_LIBS {
            let p = self.mesa_build.join(lib);
            if !p.is_file() {
                return Err(format!("nativemetal: missing {}: build Mesa compiler libs first", p.display()).into());
            }
        }

        let obj_dir = self.work.join("obj");
        fs::create_dir_all(&obj_dir)?;

        let pm4_dir = self.src.join("cpp/pm4-a740");
        let air_dir = self.src.join("cpp/air-to-nir");
        let objc_dir = self.src.join("objc/NativeAdrenoMetalV2");
        let schema_inc = self.src.join("schema/include");

        let mut compile_jobs: Vec<(String, PathBuf, Vec<String>)> = Vec::new();
        for name in PM4_SOURCES {
            let src = pm4_dir.join("src").join(name);
            let obj = obj_dir.join(format!("pm4_{}.o", name.trim_end_matches(".cpp")));
            let args = vec![
                "-std=c++20".into(),
                "-O2".into(),
                "-g".into(),
                "-fstack-protector-strong".into(),
                "-Wall".into(),
                "-Wextra".into(),
                "-Wno-missing-field-initializers".into(),
                format!("-I{}", schema_inc.display()),
                format!("-I{}", pm4_dir.join("include").display()),
                format!("-I{}", pm4_dir.join("third_party/mesa-registers/generated").display()),
                "-c".into(),
                src.to_string_lossy().into_owned(),
                "-o".into(),
                obj.to_string_lossy().into_owned(),
            ];
            compile_jobs.push((format!("pm4/{name}"), self.ios_clangxx(), args));
        }

        for name in AIR_SOURCES {
            let src = air_dir.join("src").join(name);
            let obj = obj_dir.join(format!("air_{}.o", name.trim_end_matches(".cpp")));
            let mut args = vec![
                "-std=c++20".into(),
                "-O2".into(),
                "-g".into(),
                "-fstack-protector-strong".into(),
                "-Wall".into(),
                "-Wextra".into(),
                "-DHAVE_FUNC_ATTRIBUTE_PACKED=1".into(),
                "-DNM_AIR_HAS_MESA=1".into(),
                "-DNDEBUG".into(),
                "-DUTIL_ARCH_LITTLE_ENDIAN=1".into(),
                "-DUTIL_ARCH_BIG_ENDIAN=0".into(),
                "-DHAVE_PTHREAD=1".into(),
                "-DHAVE_TIMESPEC_GET=1".into(),
                "-DHAVE_STRUCT_TIMESPEC=1".into(),
                format!("-I{}", air_dir.join("include").display()),
                format!("-I{}", air_dir.join("src").display()),
            ];
            for sub in [
                "include",
                "src",
                "src/compiler",
                "src/compiler/nir",
                "src/freedreno",
                "src/freedreno/common",
                "src/freedreno/ir3",
            ] {
                args.push("-isystem".into());
                args.push(self.mesa_src.join(sub).to_string_lossy().into_owned());
            }
            for sub in ["src", "src/compiler", "src/compiler/nir", "src/freedreno/ir3", "src/freedreno/isa"] {
                args.push("-isystem".into());
                args.push(self.mesa_build.join(sub).to_string_lossy().into_owned());
            }
            args.extend([
                "-c".into(),
                src.to_string_lossy().into_owned(),
                "-o".into(),
                obj.to_string_lossy().into_owned(),
            ]);
            compile_jobs.push((format!("air-to-nir/{name}"), self.ios_clangxx(), args));
        }

        // RustPacBoundary.c
        let pac_obj = obj_dir.join("RustPacBoundary.o");
        compile_jobs.push((
            "RustPacBoundary.c".into(),
            self.ios_clang(),
            vec![
                "-std=c11".into(),
                "-O2".into(),
                "-g".into(),
                "-fstack-protector-strong".into(),
                "-Wall".into(),
                "-Wextra".into(),
                "-c".into(),
                objc_dir.join("RustPacBoundary.c").to_string_lossy().into_owned(),
                "-o".into(),
                pac_obj.to_string_lossy().into_owned(),
            ],
        ));

        // NativeAdrenoMetalV2.mm
        let objc_obj = obj_dir.join("NativeAdrenoMetalV2.o");
        compile_jobs.push((
            "NativeAdrenoMetalV2.mm".into(),
            self.ios_clangxx(),
            vec![
                "-std=c++20".into(),
                "-O2".into(),
                "-g".into(),
                "-fstack-protector-strong".into(),
                "-fobjc-arc".into(),
                "-fno-objc-exceptions".into(),
                "-Wno-deprecated-declarations".into(),
                format!("-I{}", schema_inc.display()),
                format!("-I{}", pm4_dir.join("include").display()),
                format!("-I{}", pm4_dir.join("third_party/mesa-registers/generated").display()),
                format!("-I{}", objc_dir.display()),
                format!("-I{}", air_dir.join("include").display()),
                "-c".into(),
                objc_dir.join("NativeAdrenoMetalV2.mm").to_string_lossy().into_owned(),
                "-o".into(),
                objc_obj.to_string_lossy().into_owned(),
            ],
        ));

        // OneiOSHooks.mm (runtime-independent iOS 27 hooks: backlight, display-wide, screenrec, display-links, snapshots)
        let hooks_obj = obj_dir.join("OneiOSHooks.o");
        compile_jobs.push((
            "OneiOSHooks.mm".into(),
            self.ios_clangxx(),
            vec![
                "-std=c++20".into(),
                "-O2".into(),
                "-g".into(),
                "-fstack-protector-strong".into(),
                "-fobjc-arc".into(),
                "-Wno-deprecated-declarations".into(),
                format!("-I{}", self.work.display()),
                format!("-I{}", self.root.display()),
                "-c".into(),
                self.root.join("userland/metal/nativemetal/OneiOSHooks.mm").to_string_lossy().into_owned(),
                "-o".into(),
                hooks_obj.to_string_lossy().into_owned(),
            ],
        ));

        let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs.max(1)).build()?;
        let results: Vec<Result<()>> = pool.install(|| {
            compile_jobs
                .par_iter()
                .map(|(label, compiler, args)| {
                    let mut cmd = Command::new(compiler);
                    cmd.current_dir(self.root).args(args);
                    self.ios.apply(&mut cmd);
                    if self.ios.host != "Darwin" {
                        cmd.env("SDKROOT", &self.ios.sdk);
                    }
                    checked(&mut cmd, &format!("compile {label}"))
                })
                .collect()
        });
        for result in results {
            result?;
        }

        let staged_bundle = self.work.join("bundle/NativeAdrenoMetal.bundle");
        if staged_bundle.exists() {
            fs::remove_dir_all(&staged_bundle)?;
        }
        fs::create_dir_all(&staged_bundle)?;
        let exe = staged_bundle.join("NativeAdrenoMetal");
        let map = self.work.join("bundle/NativeAdrenoMetal.map");

        let mut link = Command::new(self.ios_clangxx());
        link.current_dir(self.root)
            .args(["-bundle", "-O2", "-Wl,-dead_strip"])
            .arg(format!("-Wl,-map,{}", map.display()));
        for name in PM4_SOURCES {
            link.arg(obj_dir.join(format!("pm4_{}.o", name.trim_end_matches(".cpp"))));
        }
        for name in AIR_SOURCES {
            link.arg(obj_dir.join(format!("air_{}.o", name.trim_end_matches(".cpp"))));
        }
        link.arg(&pac_obj).arg(&objc_obj).arg(&hooks_obj).arg(&pac_lib);
        for lib in MESA_LIBS {
            link.arg(self.mesa_build.join(lib));
        }
        link.args([
            "-framework",
            "Foundation",
            "-framework",
            "Metal",
            "-framework",
            "IOSurface",
            "-framework",
            "QuartzCore",
            "-framework",
            "IOKit",
            "-framework",
            "CoreFoundation",
            "-lz",
            "-lc++",
            "-o",
        ])
        .arg(&exe);
        self.ios.apply(&mut link);
        if self.ios.host != "Darwin" {
            link.env("SDKROOT", &self.ios.sdk);
        }
        checked(&mut link, "link NativeAdrenoMetal (UniXNU/NativeMetal)")?;

        let stats = pac::rewrite_rust_pac_branches(&exe, &map, "libnative_metal_v2_ffi_pac.a")?;
        println!(
            "nativemetal: PAC rewritten ({} blr, {} br, {} x30 left across {} objects)",
            stats.blr, stats.br, stats.x30_left, stats.object_count
        );

        let tool = std::env::current_exe()?;
        let mut sign_cmd = Command::new(&tool);
        sign_cmd.args(["ios", "sign", "--identifier", "org.blu-sharky.NativeAdrenoMetal"]).arg(&exe);
        self.ios.apply(&mut sign_cmd);
        checked(&mut sign_cmd, "sign NativeAdrenoMetal")?;

        fs::write(staged_bundle.join("Info.plist"), INFO_PLIST)?;
        Ok(())
    }

    fn finish(&self) -> Result<()> {
        job::step("NativeMetal bundle checks");
        let built = self.work.join("bundle/NativeAdrenoMetal.bundle");
        let bundle = self.out.join("NativeAdrenoMetal.bundle");
        if !built.join("NativeAdrenoMetal").is_file() {
            return Err(format!("nativemetal: no built bundle in {}", built.display()).into());
        }
        fs::create_dir_all(self.out)?;
        if bundle.exists() {
            fs::remove_dir_all(&bundle)?;
        }
        copy_tree(&built, &bundle)?;
        fs::write(bundle.join("oneios-target"), format!("{}\n", self.target))?;
        let map_src = self.work.join("bundle/NativeAdrenoMetal.map");
        if map_src.is_file() {
            fs::copy(&map_src, self.out.join("NativeAdrenoMetal.map"))?;
        }

        let frontend = bundle.join("NativeAdrenoMetal");
        verify_zero_vulkan_linkage(&frontend)?;

        let guest_stubs = self.ios.tbd.join("usr/lib/libSystem.B.tbd").is_file();
        let tool = std::env::current_exe()?;
        let mut check = Command::new(&tool);
        check.args(["ios", "macho-check"]);
        if guest_stubs {
            check.arg("--tbd").arg(&self.ios.tbd);
        } else {
            check.arg("--sdk");
            println!("nativemetal: guest shared-cache stubs unavailable; checking SDK stubs");
        }
        check.arg(&frontend);
        self.ios.apply(&mut check);
        let output = output_checked(&mut check, "check NativeAdrenoMetal Mach-O")?;
        fs::write(self.out.join("NativeAdrenoMetal.check.txt"), &output.stdout)?;
        print!("{}", String::from_utf8_lossy(&output.stdout));

        let mut record = Command::new(&tool);
        record
            .args(["ios", "metal-record"])
            .arg(self.root)
            .arg(&bundle)
            .arg(self.out.join("NativeAdrenoMetal.build.json"))
            .arg(&self.hooks)
            .arg(self.target);
        self.ios.apply(&mut record);
        checked(&mut record, "record NativeAdrenoMetal build")?;
        fs::write(self.out.join("NativeAdrenoMetal.runtime"), "nativemetal\n")?;
        println!("nativemetal: bundle {}", bundle.display());
        Ok(())
    }

    fn addon(&self) -> Result<()> {
        job::step("NativeMetal addon");
        let bundle = self.out.join("NativeAdrenoMetal.bundle");
        for name in ["NativeAdrenoMetal", "oneios-target"] {
            if !bundle.join(name).is_file() {
                return Err(
                    format!("nativemetal: incomplete bundle in {}: run the build first", self.out.display()).into()
                );
            }
        }
        let actual = fs::read_to_string(bundle.join("oneios-target"))?;
        if actual.trim() != self.target {
            return Err(format!("nativemetal: bundle target {} does not match {}", actual.trim(), self.target).into());
        }
        metal::addon(&self.out.join("NativeAdrenoMetal.gpuaddon"), Some(&bundle), None, None)?;
        Ok(())
    }
}

pub fn build(root: &Path, options: &BuildOptions<'_>) -> Result<()> {
    let b = NativeMetalBuild::new(root, options)?;
    let wants = |component| options.components.is_empty() || options.components.contains(&component);
    if wants(Component::Stage) {
        b.stage()?;
    }
    let want_mesa = wants(Component::Turnip) || wants(Component::Plugin);
    let want_plugin = wants(Component::Plugin);
    if want_mesa && want_plugin && b.jobs > 1 {
        let first = (b.jobs / 2).max(1);
        let second = (b.jobs - first).max(1);
        std::thread::scope(|scope| -> Result<()> {
            let mesa = scope.spawn(|| b.mesa_compiler_libs(first));
            let ffi = b.rust_ffi(second);
            let mesa = mesa.join().map_err(|_| "Mesa IR3 compiler build panicked")?;
            mesa?;
            ffi?;
            Ok(())
        })?;
    } else {
        if want_mesa {
            b.mesa_compiler_libs(b.jobs)?;
        }
        if want_plugin {
            b.rust_ffi(b.jobs)?;
        }
    }
    if want_plugin {
        b.plugin(b.jobs)?;
    }
    if wants(Component::Finish) {
        b.finish()?;
    }
    if wants(Component::Addon) {
        b.addon()?;
    }
    Ok(())
}

pub fn run_action(root: &Path, action: NativeMetalAction, work: Option<PathBuf>) -> Result<()> {
    let work = work.unwrap_or_else(|| root.join("out/nativemetal"));
    fs::create_dir_all(&work)?;
    let work = work.canonicalize()?;
    let src = work.join("src");
    let upstream = root.join("external/UniXNU-NativeMetal");
    if !upstream.is_dir() {
        return Err(
            "nativemetal: no external/UniXNU-NativeMetal (run scripts/setup/get-references.sh UniXNU-NativeMetal)"
                .into(),
        );
    }
    let patches_dir = root.join("userland/metal/nativemetal/patches");
    stage_source_tree(&upstream, &patches_dir, &work, &src)?;
    if matches!(action, NativeMetalAction::Test) {
        job::step("NativeMetal Rust workspace tests");
        let jobs = build_jobs();
        checked(
            Command::new("cargo")
                .current_dir(&src)
                .env("CARGO_TARGET_DIR", work.join("cargo-host-target"))
                .args(["test", "--workspace", "--jobs"])
                .arg(jobs.to_string()),
            "UniXNU/NativeMetal workspace tests",
        )?;
    }
    Ok(())
}

fn stage_source_tree(upstream: &Path, patches_dir: &Path, work: &Path, src: &Path) -> Result<()> {
    let patches = patch_files(patches_dir)?;
    let head = output_text(
        Command::new("git").arg("-C").arg(upstream).args(["rev-parse", "HEAD"]),
        "UniXNU-NativeMetal HEAD",
    )?;
    let mut stamp_input = head.into_bytes();
    for patch in &patches {
        stamp_input.extend_from_slice(&fs::read(patch)?);
    }
    let wanted = oneios_common::sha256_hex(&stamp_input);
    let stamp = work.join("src.stamp");

    if !src.join(".git").exists() {
        checked(
            Command::new("git").arg("clone").arg("-q").arg(upstream).arg(src),
            "clone UniXNU-NativeMetal work tree",
        )?;
        let _ = fs::remove_file(&stamp);
    } else if fs::read_to_string(&stamp).ok().as_deref().map(str::trim) != Some(wanted.as_str()) {
        checked(
            Command::new("git").arg("-C").arg(src).args(["fetch", "-q", "--depth", "1", "origin"]),
            "refresh UniXNU-NativeMetal work tree",
        )?;
        checked(
            Command::new("git").arg("-C").arg(src).args(["reset", "-q", "--hard", "FETCH_HEAD"]),
            "reset UniXNU-NativeMetal work tree",
        )?;
        checked(Command::new("git").arg("-C").arg(src).args(["clean", "-qfd"]), "clean UniXNU-NativeMetal work tree")?;
        let _ = fs::remove_file(&stamp);
    }

    if !stamp.is_file() {
        for patch in &patches {
            checked(
                Command::new("git").arg("-C").arg(src).arg("apply").arg(patch),
                &format!("apply {}", patch.file_name().unwrap_or_default().to_string_lossy()),
            )?;
        }
        fs::write(&stamp, format!("{wanted}\n"))?;
        println!("nativemetal: staged {} patches in {}", patches.len(), src.display());
    }
    Ok(())
}

fn verify_zero_vulkan_linkage(macho_path: &Path) -> Result<()> {
    let data = fs::read(macho_path)?;
    let macho = MachO::parse(&data)?;
    for (_, dylib) in macho.dylibs() {
        let lower = dylib.to_ascii_lowercase();
        if lower.contains("vulkan")
            || lower.contains("turnip")
            || lower.contains("metal2vulkan")
            || lower.contains("llvm")
        {
            return Err(format!("nativemetal: forbidden dylib linkage in {}: {dylib}", macho_path.display()).into());
        }
    }
    for sym in macho.symbols()? {
        if !sym.is_undefined() {
            continue;
        }
        let name = &sym.name;
        if name.contains("vkCreate")
            || name.contains("vk_icd")
            || name.contains("metal2vulkan")
            || name.contains("LLVM")
        {
            return Err(format!("nativemetal: forbidden undefined symbol in {}: {name}", macho_path.display()).into());
        }
    }
    Ok(())
}

fn find_llvm_tool(ios: &IosEnv, primary: &str, darwin_fallback: &str) -> Result<PathBuf> {
    if ios.host == "Darwin" {
        if let Ok(brew) = output_text(&mut Command::new("brew").args(["--prefix", "llvm"]), "brew llvm") {
            let candidate = PathBuf::from(brew).join("bin").join(primary);
            if oneios_ios::is_executable(&candidate) {
                return Ok(candidate);
            }
        }
        if let Ok(found) = output_text(
            Command::new("/usr/bin/xcrun").args(["--sdk", "iphoneos", "--find", darwin_fallback]),
            "xcrun find tool",
        ) {
            return Ok(PathBuf::from(found));
        }
    }
    for candidate in [
        primary,
        &format!("{primary}-23"),
        &format!("{primary}-21"),
        &format!("{primary}-20"),
        &format!("{primary}-19"),
    ] {
        if let Some(path) = find_on_path(candidate) {
            return Ok(path);
        }
    }
    Err(format!("nativemetal: cannot find {primary} on PATH").into())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|p| oneios_ios::is_executable(p))
}

fn patch_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if dir.is_dir() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension() == Some(OsStr::new("patch")) {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let mut entries: Vec<_> = fs::read_dir(source)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
            fs::set_permissions(&to, entry.metadata()?.permissions())?;
        }
    }
    Ok(())
}
