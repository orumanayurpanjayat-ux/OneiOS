#!/system/bin/sh
# Clean temporary boot markers on uninstall; keep iOS disk images intact in /data/local/tmp/oneos-ios.
rm -f /data/local/tmp/oneos-ios/boot-to-ios.once /data/local/tmp/oneos-ios/return-to-oneui.once /data/local/tmp/oneos-ios/.returned-oneui.ts /data/local/tmp/oneos-ios/.boot-handled.ts 2>/dev/null || true
exit 0
