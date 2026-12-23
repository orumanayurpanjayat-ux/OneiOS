# Sourced by env.sh and the toolchain check. Keep the probe aligned with IosEnv
# and the iKernel camera provider's Objective-C compile.
ios_clang_supports_guest() {
  "$1" -target arm64e-apple-ios27.0 -Werror -fno-objc-msgsend-selector-stubs \
    -x objective-c -c /dev/null -o /dev/null >/dev/null 2>&1
}

ios_default_linux_clang() {
  [ "$#" -ne 0 ] || set -- /usr/bin/clang clang
  for _ios_cc do
    if ios_clang_supports_guest "$_ios_cc"; then
      command -v "$_ios_cc"
      return
    fi
  done
  echo "ios toolchain: no clang supports -fno-objc-msgsend-selector-stubs for arm64e iOS (install a compatible system clang or set IOS_CLANG)" >&2
  return 1
}
