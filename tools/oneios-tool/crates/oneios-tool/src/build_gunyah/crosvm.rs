// SPDX-License-Identifier: Apache-2.0
//! `build gunyah crosvm`: Droid-VM/crosvm for aarch64-linux-android, with the libraries it links statically.
//!
//! Ported from Cris's crosvm/build.sh (crisazas/OneOS 732c97e, Apache-2.0). Same pins, flags, sources and features;
//! the NDK is OneiOS's pinned one (`build_runtime::android_ndk`, as every other Android binary of the runtime), and
//! the C shims are checked-in files (runtime/gunyah/shim). Steps, each skipped when its output is there:
//!   libcap.a, libminijail.a (+ .pc), libprocessgroup.a (dlopen shim), libvncserver.a + libvnc_server_bridge.a,
//!   libdrm_shim.a, libepoxy.a (meson), libvirglrenderer.a (drm2kgsl Adreno 830 + Venus), the droidvm-shim boot shim,
//!   then crosvm itself (cargo, Rust 1.85.1) into out/gunyah/host/crosvm.

use super::{checked, copy, need, Ctx, Result, ANDROID_API, CROSVM_RUST};
use oneios_common::job;
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Cris's crosvm features for the S25.
pub(crate) const FEATURES: &str = "gunyah,gpu,virgl_renderer,vnc,kms_display,media,qcow,net,audio,audio_aaudio,\
balloon,config-file,usb,android-sparse,default-no-sandbox";

const MINIJAIL_SOURCES: [&str; 8] = [
    "bpf.c",
    "landlock_util.c",
    "libminijail.c",
    "signal_handler.c",
    "syscall_filter.c",
    "syscall_wrapper.c",
    "system.c",
    "util.c",
];

const VNC_SOURCES: [&str; 30] = [
    "src/libvncserver/main.c",
    "src/libvncserver/rfbserver.c",
    "src/libvncserver/rfbregion.c",
    "src/libvncserver/auth.c",
    "src/libvncserver/sockets.c",
    "src/libvncserver/stats.c",
    "src/libvncserver/corre.c",
    "src/libvncserver/hextile.c",
    "src/libvncserver/rre.c",
    "src/libvncserver/translate.c",
    "src/libvncserver/cutpaste.c",
    "src/libvncserver/httpd.c",
    "src/libvncserver/cursor.c",
    "src/libvncserver/font.c",
    "src/libvncserver/draw.c",
    "src/libvncserver/selbox.c",
    "src/libvncserver/cargs.c",
    "src/libvncserver/ultra.c",
    "src/libvncserver/scale.c",
    "src/common/vncauth.c",
    "src/common/sockets.c",
    "src/common/crypto_included.c",
    "src/common/sha1.c",
    "src/common/d3des.c",
    "src/libvncserver/rfbssl_none.c",
    "src/libvncserver/zlib.c",
    "src/libvncserver/zrle.c",
    "src/libvncserver/zrleoutstream.c",
    "src/libvncserver/zrlepalettehelper.c",
    "src/common/minilzo.c",
];

const VNC_FLAGS: &[&str] = &[
    "-O2",
    "-fPIC",
    "-DLIBVNCSERVER_HAVE_LIBZ",
    "-Wno-unused-parameter",
    "-Wno-sign-compare",
    "-Wno-missing-field-initializers",
    "-Wno-implicit-function-declaration",
    "-Wno-pointer-sign",
    "-Wno-incompatible-pointer-types-discards-qualifiers",
    "-Wno-user-defined-warnings",
    "-Wno-int-conversion",
];

const VIRGL_SOURCES: [&str; 71] = [
    "src/gallium/auxiliary/cso_cache/cso_cache.c",
    "src/gallium/auxiliary/cso_cache/cso_hash.c",
    "src/gallium/auxiliary/tgsi/tgsi_build.c",
    "src/gallium/auxiliary/tgsi/tgsi_dump.c",
    "src/gallium/auxiliary/tgsi/tgsi_info.c",
    "src/gallium/auxiliary/tgsi/tgsi_iterate.c",
    "src/gallium/auxiliary/tgsi/tgsi_parse.c",
    "src/gallium/auxiliary/tgsi/tgsi_sanity.c",
    "src/gallium/auxiliary/tgsi/tgsi_scan.c",
    "src/gallium/auxiliary/tgsi/tgsi_strings.c",
    "src/gallium/auxiliary/tgsi/tgsi_text.c",
    "src/gallium/auxiliary/tgsi/tgsi_util.c",
    "src/gallium/auxiliary/util/u_debug_describe.c",
    "src/gallium/auxiliary/util/u_format.c",
    "src/gallium/auxiliary/util/u_hash_table.c",
    "src/gallium/auxiliary/util/u_texture.c",
    "src/virgl_fence.c",
    "src/drm/drm_context.c",
    "src/drm/drm_fence.c",
    "src/drm/drm_renderer.c",
    "src/drm/drm_util.c",
    "src/drm/drm2kgsl/drm2kgsl_renderer.c",
    "src/mesa/util/anon_file.c",
    "src/mesa/util/bitscan.c",
    "src/mesa/util/hash_table.c",
    "src/mesa/util/os_file.c",
    "src/mesa/util/os_misc.c",
    "src/mesa/util/ralloc.c",
    "src/mesa/util/u_cpu_detect.c",
    "src/mesa/util/u_debug.c",
    "src/mesa/util/u_math.c",
    "src/venus/vkr_acceleration_structure.c",
    "src/venus/vkr_allocator.c",
    "src/venus/vkr_buffer.c",
    "src/venus/vkr_command_buffer.c",
    "src/venus/vkr_common.c",
    "src/venus/vkr_context.c",
    "src/venus/vkr_cs.c",
    "src/venus/vkr_descriptor_heap.c",
    "src/venus/vkr_descriptor_set.c",
    "src/venus/vkr_device.c",
    "src/venus/vkr_device_memory.c",
    "src/venus/vkr_host_copy.c",
    "src/venus/vkr_image.c",
    "src/venus/vkr_instance.c",
    "src/venus/vkr_library.c",
    "src/venus/vkr_physical_device.c",
    "src/venus/vkr_pipeline.c",
    "src/venus/vkr_query_pool.c",
    "src/venus/vkr_queue.c",
    "src/venus/vkr_render_pass.c",
    "src/venus/vkr_renderer.c",
    "src/venus/vkr_ring.c",
    "src/venus/vkr_transport.c",
    "src/venus/vkr_virgl_adapter.c",
    "src/iov.c",
    "src/virgl_context.c",
    "src/virglrenderer.c",
    "src/virgl_resource.c",
    "src/virgl_util.c",
    "src/vrend_blitter.c",
    "src/vrend_debug.c",
    "src/vrend_decode.c",
    "src/vrend_formats.c",
    "src/vrend_object.c",
    "src/vrend_renderer.c",
    "src/vrend_shader.c",
    "src/vrend_tweaks.c",
    "src/vrend_winsys.c",
    "src/vrend_winsys_egl.c",
    "src/vrend_winsys_gbm_stubs.c",
];

/// virglrenderer's include folders (Cris's VIRGL_CFLAGS, in order).
const VIRGL_INCLUDES: [&str; 14] = [
    "prebuilt-intermediates",
    "prebuilt-intermediates/venus",
    "src",
    "src/drm",
    "src/drm/drm-uapi",
    "src/gallium/auxiliary",
    "src/gallium/auxiliary/util",
    "src/gallium/include",
    "src/mesa",
    "src/mesa/compat",
    "src/mesa/pipe",
    "src/mesa/util",
    "src/venus",
    "",
];

/// The NDK's tools for one build.
struct Ndk {
    cc: PathBuf,
    ar: PathBuf,
    ranlib: PathBuf,
    strip: PathBuf,
    objcopy: PathBuf,
    sysroot: PathBuf,
}

impl Ndk {
    fn find() -> Result<Ndk> {
        let (_ndk, cc) = crate::build_ikernel::ndk_clang(ANDROID_API, false)?;
        let bin = cc.parent().ok_or("the NDK clang has no folder")?.to_path_buf();
        let ndk = Ndk {
            ar: bin.join("llvm-ar"),
            ranlib: bin.join("llvm-ranlib"),
            strip: bin.join("llvm-strip"),
            objcopy: bin.join("llvm-objcopy"),
            sysroot: bin.parent().ok_or("the NDK bin has no folder")?.join("sysroot"),
            cc,
        };
        need(&ndk.sysroot, "the NDK's sysroot")?;
        Ok(ndk)
    }

    /// Compiles each (source, object) pair with the same flags, in parallel.
    fn compile(&self, flags: &[String], units: &[(PathBuf, PathBuf)], what: &str) -> Result<()> {
        let progress = job::Progress::new(what, "files", units.len() as u64);
        units.par_iter().try_for_each(|(source, object)| {
            checked(Command::new(&self.cc).args(flags).arg("-c").arg(source).arg("-o").arg(object), what)?;
            progress.add(1);
            Ok::<(), String>(())
        })
    }

    fn archive(&self, out: &Path, objects: &[PathBuf]) -> Result<()> {
        let _ = fs::remove_file(out);
        checked(Command::new(&self.ar).arg("rcs").arg(out).args(objects), "llvm-ar")
    }
}

fn mkdir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        mkdir(dir)?;
    }
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn include(dir: &Path) -> String {
    format!("-I{}", dir.display())
}

/// "src/a/b.c" becomes "src_a_b.o" (Cris's `tr '/' '_'`).
pub(crate) fn object_name(source: &str) -> String {
    format!("{}.o", source.trim_end_matches(".c").replace('/', "_"))
}

pub(crate) fn pkgconfig(deps: &Path, name: &str, version: &str, description: &str, cflags: &str, libs: &str) -> String {
    format!(
        "prefix={}\nlibdir=${{prefix}}/lib\nincludedir=${{prefix}}/include\n\nName: {name}\nDescription: {description}\n\
         Version: {version}\nLibs: -L${{libdir}} {libs}\nCflags: {cflags}\n",
        deps.display()
    )
}

fn libcap(ndk: &Ndk, src: &Path, deps: &Path) -> Result<()> {
    if deps.join("lib/libcap.a").is_file() {
        return Ok(());
    }
    job::step("libcap.a");
    let build = deps.join("libcap-build");
    let _ = fs::remove_dir_all(&build);
    checked(Command::new("cp").arg("-a").arg(src).arg(&build), "copy libcap")?;
    checked(
        Command::new("make")
            .arg("-C")
            .arg(build.join("libcap"))
            .arg(format!("CC={}", ndk.cc.display()))
            .arg(format!("AR={}", ndk.ar.display()))
            .arg(format!("RANLIB={}", ndk.ranlib.display()))
            .args(["BUILD_CC=gcc", "BUILD_CFLAGS=-O2", "DYNAMIC=no", "PAM_CAP=no", "GOLANG=no", "INDENT=", "libcap.a"]),
        "libcap make",
    )?;
    copy(&build.join("libcap/libcap.a"), &deps.join("lib/libcap.a"))?;
    copy(&build.join("libcap/include/sys/capability.h"), &deps.join("include/sys/capability.h"))?;
    let uapi = build.join("libcap/include/uapi");
    if uapi.is_dir() {
        checked(Command::new("cp").arg("-rf").arg(&uapi).arg(deps.join("include/")), "copy libcap uapi")?;
    }
    Ok(())
}

fn minijail(ndk: &Ndk, root: &Path, src: &Path, deps: &Path) -> Result<()> {
    if deps.join("lib/libminijail.a").is_file() {
        return Ok(());
    }
    job::step("libminijail.a");
    let build = deps.join("minijail-build");
    let _ = fs::remove_dir_all(&build);
    mkdir(&build)?;
    let includes = [include(src), include(&deps.join("include"))];
    for name in ["syscalls", "constants"] {
        let pre = build.join(format!("gen_{name}.i"));
        let out = fs::File::create(&pre).map_err(|e| format!("{}: {e}", pre.display()))?;
        checked(
            Command::new(&ndk.cc)
                .args(["-dD", "-E"])
                .args(&includes)
                .arg(src.join(format!("gen_{name}.c")))
                .stdout(out),
            "minijail generator",
        )?;
        checked(
            Command::new(src.join(format!("gen_{name}.sh"))).arg(&pre).arg(build.join(format!("lib{name}.c"))),
            "minijail generator",
        )?;
    }
    // system.c with the NDK securebits patch, in the build folder (Cris's minijail-ndk-securebits.patch).
    copy(&src.join("system.c"), &build.join("system.c"))?;
    for patch in super::patch_files(root, &["minijail"])? {
        super::apply_patch(&build, &patch)?;
    }
    let mut flags: Vec<String> = [
        "-O2",
        "-fPIC",
        "-D_FILE_OFFSET_BITS=64",
        "-DALLOW_DEBUG_LOGGING",
        "-DALLOW_DUPLICATE_SYSCALLS",
        "-DDEFAULT_PIVOT_ROOT=\"/var/empty\"",
        "-DBINDMOUNT_ALLOWED_PREFIXES=\"\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    flags.extend(includes);
    flags.push("-Wall".into());
    let mut units: Vec<(PathBuf, PathBuf)> = MINIJAIL_SOURCES
        .iter()
        .map(|s| {
            let source = if *s == "system.c" { build.join(s) } else { src.join(s) };
            (source, build.join(s.replace(".c", ".o")))
        })
        .collect();
    for generated in ["libsyscalls.c", "libconstants.c"] {
        units.push((build.join(generated), build.join(generated.replace(".c", ".o"))));
    }
    ndk.compile(&flags, &units, "minijail")?;
    let objects: Vec<PathBuf> = units.into_iter().map(|(_, o)| o).collect();
    ndk.archive(&deps.join("lib/libminijail.a"), &objects)?;
    copy(&src.join("libminijail.h"), &deps.join("include/libminijail.h"))?;
    write(
        &deps.join("lib/pkgconfig/libminijail.pc"),
        &pkgconfig(
            deps,
            "libminijail",
            "18",
            "Minijail static library for Android arm64",
            "-I${includedir}",
            "-lminijail -lcap",
        ),
    )
}

/// One checked-in shim compiled into a static library, rebuilt when the shim changes.
fn shim_library(ndk: &Ndk, root: &Path, deps: &Path, source: &str, library: &str, flags: &[String]) -> Result<()> {
    let from = root.join("runtime/gunyah/shim").join(source);
    let copy_path = deps.join(source);
    let lib = deps.join("lib").join(library);
    let same = fs::read(&from).ok().is_some_and(|a| fs::read(&copy_path).ok() == Some(a));
    if same && lib.is_file() {
        return Ok(());
    }
    job::step(library);
    copy(&from, &copy_path)?;
    let object = deps.join(source.replace(".c", ".o"));
    ndk.compile(flags, &[(copy_path, object.clone())], library)?;
    ndk.archive(&lib, &[object])
}

fn vnc(ndk: &Ndk, src: &Path, crosvm: &Path, deps: &Path) -> Result<()> {
    if deps.join("lib/libvncserver.a").is_file() && deps.join("lib/libvnc_server_bridge.a").is_file() {
        return Ok(());
    }
    job::step("libvncserver.a");
    let build = deps.join("vnc-build");
    let _ = fs::remove_dir_all(&build);
    let rfb = build.join("inc/rfb");
    mkdir(&rfb)?;
    for entry in fs::read_dir(src.join("include/rfb")).map_err(|e| format!("libvncserver: {e}"))?.flatten() {
        copy(&entry.path(), &rfb.join(entry.file_name()))?;
    }
    // Only NDK zlib: no JPEG encodings (Cris's sed on rfbconfig.h).
    let config = rfb.join("rfbconfig.h");
    let text = fs::read_to_string(&config).map_err(|e| format!("{}: {e}", config.display()))?;
    let kept: Vec<&str> = text.lines().filter(|l| !l.contains("LIBVNCSERVER_HAVE_LIBJPEG")).collect();
    write(&config, &(kept.join("\n") + "\n"))?;
    let mut flags: Vec<String> = VNC_FLAGS.iter().map(|s| s.to_string()).collect();
    flags.splice(
        3..3,
        [include(&build.join("inc")), include(&src.join("src/libvncserver")), include(&src.join("src/common"))],
    );
    let units: Vec<(PathBuf, PathBuf)> =
        VNC_SOURCES.iter().map(|s| (src.join(s), build.join(object_name(s)))).collect();
    ndk.compile(&flags, &units, "libvncserver")?;
    ndk.archive(&deps.join("lib/libvncserver.a"), &units.iter().map(|(_, o)| o.clone()).collect::<Vec<_>>())?;
    let bridge = crosvm.join("gpu_display/src");
    let flags: Vec<String> =
        vec!["-O2".into(), "-fPIC".into(), "-std=gnu11".into(), include(&bridge), include(&build.join("inc"))];
    let units: Vec<(PathBuf, PathBuf)> = ["vnc_server_bridge.c", "vnc_h264_rfb.c"]
        .iter()
        .map(|s| (bridge.join(s), build.join(s.replace(".c", ".o"))))
        .collect();
    ndk.compile(&flags, &units, "crosvm VNC bridge")?;
    ndk.archive(&deps.join("lib/libvnc_server_bridge.a"), &units.into_iter().map(|(_, o)| o).collect::<Vec<_>>())
}

fn epoxy(ctx: &Ctx, ndk: &Ndk, src: &Path, deps: &Path) -> Result<()> {
    if deps.join("lib/libepoxy.a").is_file() {
        return Ok(());
    }
    job::step("libepoxy.a (meson)");
    let build = deps.join("epoxy-build");
    let _ = fs::remove_dir_all(&build);
    let cross = build.join("android-arm64.ini");
    write(
        &cross,
        &format!(
            "[binaries]\nc = '{}'\nar = '{}'\nstrip = '{}'\npkgconfig = 'pkg-config'\n\n[built-in options]\n\
             c_args = ['-O2', '-fPIC']\n\n[host_machine]\nsystem = 'android'\ncpu_family = 'aarch64'\n\
             cpu = 'aarch64'\nendian = 'little'\n",
            ndk.cc.display(),
            ndk.ar.display(),
            ndk.strip.display()
        ),
    )?;
    crate::build_ikernel::logged(
        Command::new("meson")
            .arg("setup")
            .arg(build.join("build"))
            .arg(src)
            .arg("--cross-file")
            .arg(&cross)
            .arg("--prefix")
            .arg(deps)
            .args(["--libdir", "lib", "-Ddefault_library=static", "-Degl=yes", "-Dglx=no", "-Dx11=false"])
            .args(["-Dtests=false", "-Ddocs=false"]),
        &ctx.log("epoxy-meson"),
        "libepoxy meson setup",
        |_| {},
    )?;
    crate::build_ikernel::logged(
        Command::new("ninja").arg("-j").arg(ctx.jobs.to_string()).arg("-C").arg(build.join("build")).arg("install"),
        &ctx.log("epoxy-ninja"),
        "libepoxy ninja",
        crate::build_ikernel::ninja_progress("libepoxy"),
    )
}

fn virglrenderer(ndk: &Ndk, root: &Path, src: &Path, deps: &Path) -> Result<()> {
    let lib = deps.join("lib/libvirglrenderer.a");
    // ctx.source already reset the tree when a patch changed; the library follows the same signature.
    let sig =
        super::patch_signature(super::pin("virglrenderer").commit, &super::patch_files(root, &["virglrenderer"])?)?;
    let sig_file = deps.join("lib/.virgl-patches.sig");
    if lib.is_file() && fs::read_to_string(&sig_file).ok().as_deref() == Some(sig.as_str()) {
        return Ok(());
    }
    job::step("libvirglrenderer.a (drm2kgsl, Venus)");
    let build = deps.join("virgl-build");
    let _ = fs::remove_dir_all(&build);
    mkdir(&build)?;
    let mut flags: Vec<String> =
        ["-O2", "-fPIC", "-std=gnu17", "-DHAVE_CONFIG_H", "-D__USE_GNU", "-DHAVE_MEMFD_CREATE=1", "-include"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    flags.push(src.join("prebuilt-intermediates/config.h").display().to_string());
    flags.extend(
        [
            "-Wno-unused-parameter",
            "-Wno-sign-compare",
            "-Wno-missing-field-initializers",
            "-Wno-unused-function",
            "-Wno-unused-variable",
            "-Wno-deprecated-declarations",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    flags.push(include(&root.join("runtime/gunyah/shim/include")));
    flags.push(include(&deps.join("include")));
    for dir in VIRGL_INCLUDES.iter().filter(|d| !d.is_empty()) {
        flags.push(include(&src.join(dir)));
    }
    flags.push(include(&ndk.sysroot.join("usr/include/drm")));

    // u_format_table.c from the pinned u_format.csv, by virglrenderer's own generator (pinned code of that project,
    // CLAUDE.md allows other projects' pinned Python in their own build). Not -I: it drops the script's own folder
    // from sys.path, and the generator imports its sibling u_format_parse. -E and -s still ignore PYTHON* and the
    // user site, -B writes no .pyc into the pinned tree, and the working folder is the generator's own.
    let table = build.join("u_format_table.c");
    let out = fs::File::create(&table).map_err(|e| format!("{}: {e}", table.display()))?;
    let util = src.join("src/gallium/auxiliary/util");
    checked(
        Command::new("python3")
            .args(["-E", "-s", "-B"])
            .current_dir(&util)
            .arg(util.join("u_format_table.py"))
            .arg(util.join("u_format.csv"))
            .stdout(out),
        "u_format_table.py",
    )?;
    let mut units: Vec<(PathBuf, PathBuf)> = vec![(table, build.join("u_format_table.o"))];
    units.extend(VIRGL_SOURCES.iter().map(|s| (src.join(s), build.join(object_name(s)))));
    ndk.compile(&flags, &units, "virglrenderer")?;
    ndk.archive(&lib, &units.into_iter().map(|(_, o)| o).collect::<Vec<_>>())?;
    write(&sig_file, &sig)?;
    copy(&src.join("src/virglrenderer.h"), &deps.join("include/virgl/virglrenderer.h"))?;
    Ok(())
}

pub(crate) fn build(ctx: &Ctx) -> Result<()> {
    let ndk = Ndk::find()?;
    let crosvm = ctx.source("crosvm", &["crosvm"])?;
    let virgl = ctx.source("virglrenderer", &["virglrenderer"])?;
    ctx.source("virtio-media", &[])?;
    let v4l2r = ctx.source("v4l2r", &["v4l2r"])?;
    let epoxy_src = ctx.source("libepoxy", &[])?;
    let minijail_src = ctx.source("minijail", &[])?;
    let libcap_src = ctx.source("libcap", &[])?;
    let vnc_src = ctx.source("libvncserver", &[])?;
    let deps = ctx.work("crosvm-deps");
    mkdir(&deps.join("lib/pkgconfig"))?;
    mkdir(&deps.join("include/sys"))?;

    libcap(&ndk, &libcap_src, &deps)?;
    minijail(&ndk, &ctx.root, &minijail_src, &deps)?;
    shim_library(&ndk, &ctx.root, &deps, "processgroup_shim.c", "libprocessgroup.a", &["-O2".into(), "-fPIC".into()])?;
    vnc(&ndk, &vnc_src, &crosvm, &deps)?;
    let drm_flags = vec!["-O2".into(), "-fPIC".into(), include(&ctx.root.join("runtime/gunyah/shim/include"))];
    shim_library(&ndk, &ctx.root, &deps, "drm_shim.c", "libdrm_shim.a", &drm_flags)?;
    epoxy(ctx, &ndk, &epoxy_src, &deps)?;
    virglrenderer(&ndk, &ctx.root, &virgl, &deps)?;
    write(
        &deps.join("lib/pkgconfig/virglrenderer.pc"),
        &pkgconfig(
            &deps,
            "virglrenderer",
            "1.0.1",
            "Droid-VM virglrenderer (drm2kgsl Adreno 830 + Venus) static library",
            "-I${includedir}/virgl",
            "-lvirglrenderer -lepoxy -ldrm_shim -llog -ldl -lm",
        ),
    )?;

    let target = ctx.work("crosvm-target");
    let shim = crosvm.join("hypervisor/src/gunyah/shim.bin");
    if !shim.is_file() {
        job::step("droidvm-shim (aarch64-unknown-none-softfloat)");
        crate::build_ikernel::logged(
            Command::new("cargo")
                .args(["build", "--release", "--bin", "droidvm-shim", "--target", "aarch64-unknown-none-softfloat"])
                .arg("--jobs")
                .arg(ctx.jobs.to_string())
                .current_dir(crosvm.join("droidvm-shim"))
                .env("RUSTUP_TOOLCHAIN", CROSVM_RUST)
                .env("CARGO_TARGET_DIR", target.join("shim")),
            &ctx.log("droidvm-shim"),
            "droidvm-shim",
            crate::build_ikernel::cargo_progress("droidvm-shim"),
        )?;
        checked(
            Command::new(&ndk.objcopy)
                .args(["-O", "binary"])
                .arg(target.join("shim/aarch64-unknown-none-softfloat/release/droidvm-shim"))
                .arg(&shim),
            "llvm-objcopy droidvm-shim",
        )?;
    }

    job::step("crosvm (aarch64-linux-android)");
    let resource = Command::new(&ndk.cc).arg("-print-resource-dir").output().map_err(|e| format!("clang: {e}"))?;
    let resource = String::from_utf8_lossy(&resource.stdout).trim().to_owned();
    let v4l2_inc = deps.join("v4l2_inc");
    copy(&ndk.sysroot.join("usr/include/linux/videodev2.h"), &v4l2_inc.join("videodev2.h"))?;
    let libclang = libclang_dir().ok_or("no libclang.so for bindgen (apt install libclang-dev)")?;
    let link = "-C link-arg=-laaudio -C link-arg=-lvnc_server_bridge -C link-arg=-lvncserver -C link-arg=-lz";
    crate::build_ikernel::logged(
        Command::new("cargo")
            .args(["build", "--release", "--target", "aarch64-linux-android", "--no-default-features"])
            .arg("--jobs")
            .arg(ctx.jobs.to_string())
            .args(["--features", FEATURES, "--config"])
            .arg(format!("patch.crates-io.v4l2r.path=\"{}\"", v4l2r.join("lib").display()))
            .current_dir(&crosvm)
            .env("LIBCLANG_PATH", libclang)
            .env("RUSTUP_TOOLCHAIN", CROSVM_RUST)
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", &ndk.cc)
            .env("CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS", link)
            .env("CC_aarch64_linux_android", &ndk.cc)
            .env("AR_aarch64_linux_android", &ndk.ar)
            .env("RANLIB_aarch64_linux_android", &ndk.ranlib)
            .env("PKG_CONFIG_ALLOW_CROSS", "1")
            .env("PKG_CONFIG_PATH", deps.join("lib/pkgconfig"))
            .env("MINIJAIL_DIR", &minijail_src)
            .env("MINIJAIL_BINDGEN_TARGET", "aarch64-linux-android")
            .env("V4L2R_VIDEODEV2_H_PATH", &v4l2_inc)
            .env("CROSVM_USE_SYSTEM_VIRGLRENDERER", "1")
            .env("CROSVM_USE_SYSTEM_MINIGBM", "1")
            .env(
                "BINDGEN_EXTRA_CLANG_ARGS",
                format!(
                    "--target=aarch64-linux-android{ANDROID_API} --sysroot={} -resource-dir={resource} -I{}",
                    ndk.sysroot.display(),
                    deps.join("include").display()
                ),
            ),
        &ctx.log("crosvm"),
        "crosvm",
        crate::build_ikernel::cargo_progress("crosvm"),
    )?;
    let out = ctx.host().join("crosvm");
    copy(&target.join("aarch64-linux-android/release/crosvm"), &out)?;
    checked(Command::new(&ndk.strip).arg("--strip-unneeded").arg(&out), "llvm-strip crosvm")?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&out, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("crosvm: {} (sha256 {})", out.display(), super::sha256_file(&out)?);
    Ok(())
}

/// The folder of the host's libclang (Cris's `find /usr/lib -name 'libclang-*.so*'`), or LIBCLANG_PATH.
fn libclang_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LIBCLANG_PATH") {
        return Some(dir.into());
    }
    let mut stack = vec![PathBuf::from("/usr/lib")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).ok()?.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() && !path.is_symlink() {
                stack.push(path);
            } else if name.starts_with("libclang-") && name.contains(".so") || name.starts_with("libclang.so") {
                return path.parent().map(Path::to_path_buf);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_names_are_cris() {
        assert_eq!(object_name("src/venus/vkr_cs.c"), "src_venus_vkr_cs.o");
        let mut names: Vec<String> = VIRGL_SOURCES.iter().map(|s| object_name(s)).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), VIRGL_SOURCES.len(), "two sources would share an object");
    }

    #[test]
    fn the_pkgconfig_files_are_cris() {
        let pc = pkgconfig(Path::new("/d"), "libminijail", "18", "Minijail", "-I${includedir}", "-lminijail -lcap");
        assert!(pc.starts_with("prefix=/d\nlibdir=${prefix}/lib\n"));
        assert!(pc.contains("\nVersion: 18\nLibs: -L${libdir} -lminijail -lcap\nCflags: -I${includedir}\n"));
    }

    #[test]
    fn the_features_are_the_s25_set() {
        let features: Vec<&str> = FEATURES.split(',').collect();
        for f in ["gunyah", "kms_display", "virgl_renderer", "audio_aaudio", "default-no-sandbox"] {
            assert!(features.contains(&f), "{f}");
        }
        assert!(features.iter().all(|f| !f.is_empty() && !f.contains(' ')));
    }

    #[test]
    fn the_shims_are_checked_in() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../runtime/gunyah/shim");
        for f in [
            "processgroup_shim.c",
            "drm_shim.c",
            "include/xf86drm.h",
            "include/cutils/properties.h",
            "include/log/log.h",
        ] {
            let text = fs::read_to_string(root.join(f)).unwrap();
            assert!(text.starts_with("// SPDX-License-Identifier: Apache-2.0"), "{f}");
        }
    }
}
