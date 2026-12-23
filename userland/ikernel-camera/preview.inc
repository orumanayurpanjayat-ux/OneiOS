// SPDX-License-Identifier: GPL-3.0-or-later
// V54 advertises multiple selectable ports. The ISP supplies exactly one
// NV12 stream at a time, so a preview cannot negotiate SynchronizedSlaveFrame.
// Keep the stitcher's transforms and zoom overlay on its single-stream path.
typedef struct { int x, y; } OneIOSBinning;
typedef id (*OneIOSPreviewInit)(id, SEL, id, BOOL, OneIOSBinning, BOOL, int, id,
                               BOOL, BOOL, BOOL, BOOL, id, id, BOOL, BOOL, BOOL, float,
                               BOOL, BOOL, BOOL, BOOL);
static OneIOSPreviewInit oneios_original_preview_init;

static id oneios_preview_init(id self, SEL cmd, NSDictionary *info, BOOL multi, OneIOSBinning binning,
                              BOOL horizontal, int registration, id queue, BOOL excludeStatic,
                              BOOL macro, BOOL depth, BOOL styles, id framing, id orientations,
                              BOOL singleOverCapture, BOOL parallax, BOOL pip, float pipMin,
                              BOOL singlePip, BOOL preallocate, BOOL offset, BOOL propagate) {
  if ([info isKindOfClass:[NSDictionary class]] && info[@"PortTypeBack"]) {
    multi = NO;
    singlePip = YES;
  }
  return oneios_original_preview_init(self, cmd, info, multi, binning, horizontal, registration,
      queue, excludeStatic, macro, depth, styles, framing, orientations, singleOverCapture,
      parallax, pip, pipMin, singlePip, preallocate, offset, propagate);
}

static void oneios_install_preview(void) {
  Class node = objc_getClass("BWPreviewStitcherNode");
  if (!node) return;
  @synchronized ((id)node) {
    if (oneios_original_preview_init) return;
    SEL init = sel_registerName("initWithCameraInfoByPortType:multiCameraStitchingEnabled:sensorBinningFactor:"
        "inputBuffersHaveHorizontalOverscanOnly:registrationType:registrationMetalCommandQueue:"
        "excludeStaticComponentFromAlignmentShifts:superWideFallbackForMacroSceneEnabled:propagateDepth:"
        "propagateStyles:smartFramingZoomFactorsByFieldOfView:sensorOrientationByPortType:"
        "singleCameraOverCaptureEnabled:parallaxMitigationBasedOnZoomFactorEnabled:zoomPIPOverlayEnabled:"
        "zoomPIPMinimumUIZoomFactor:zoomPIPSingleStreamModeEnabled:preallocateOutputBufferPool:"
        "primaryCaptureRectCenterYPixelOffsetEnabled:propagatePrimaryPreviewSource:");
    Method method = class_getInstanceMethod(node, init);
    const char *types = method ? method_getTypeEncoding(method) : NULL;
    // Exact arm64e encoding on 24C69, including the two-int binning structure.
    if (!types || strcmp(types, "@116@0:8@16B24{?=ii}28B36i40@44B52B56B60B64@68@76B84B88B92f96B100B104B108B112")) return;
    oneios_original_preview_init = (OneIOSPreviewInit)method_getImplementation(method);
    if (oneios_original_preview_init) method_setImplementation(method, (IMP)oneios_preview_init);
  }
}

// OneiOS multiplexes the physical lenses on Back. BWGraph waits for a first
// sample from every active source, even when a secondary's outputs are off.
// Keep the virtual device's lens inventory and zoom bases, but build only
// one source node for this transport. Preserve the collection class.
static id (*oneios_original_ports)(id, SEL);
static id oneios_transport_ports(id self, SEL cmd) {
  id ports = oneios_original_ports(self, cmd);
  if (![ports isKindOfClass:[NSArray class]] && ![ports isKindOfClass:[NSSet class]]) return ports;
  if ([ports count] < 2 || ![ports containsObject:@"PortTypeBack"]) return ports;
  for (id port in ports) if (!oneios_still_port(port)) return ports;
  if ([ports isKindOfClass:[NSSet class]]) return [NSSet setWithObject:@"PortTypeBack"];
  return @[@"PortTypeBack"];
}
// The graph sees the physical frame on its wide source. Its optical base must
// follow the delivered lens, otherwise BW crops an already-telephoto image as
// though it came from the wide sensor.
static float oneios_mux_camera_base_zoom(float base, uint32_t role) {
  if (role == ONEIOS_ROLE_TELE3) return base * 3.0f;
  if (role == ONEIOS_ROLE_TELE5) return base * 5.0f;
  if (role == ONEIOS_ROLE_FRONT) return base * ONEIOS_FRONT_UI_BASE_ZOOM;
  return base;
}
typedef float (*OneIOSStreamBaseZoom)(id, SEL);
static OneIOSStreamBaseZoom oneios_original_stream_base;
static OneIOSStreamBaseZoom oneios_original_stream_base_after_gdc;

static float oneios_graph_stream_base(id stream, float base) {
  // CameraUI's front "1x" is 1.585x of the iPhone front sensor. The S26 front
  // sensor's native field already matches that 1x view, so make the graph treat
  // 1.585 as its base instead of cropping the native stream by 1.585.
  if ([@"PortTypeFront" isEqual:oneios_still_get(stream, "portType")])
    return oneios_mux_camera_base_zoom(base, ONEIOS_ROLE_FRONT);
  uint32_t role = __atomic_load_n(&g_oneios_mux_frame_role, __ATOMIC_RELAXED);
  if ((role != ONEIOS_ROLE_TELE3 && role != ONEIOS_ROLE_TELE5) ||
      ![@"PortTypeBack" isEqual:oneios_still_get(stream, "portType")]) return base;
  return oneios_mux_camera_base_zoom(base, role);
}

static float oneios_stream_base(id self, SEL cmd) {
  return oneios_graph_stream_base(self, oneios_original_stream_base(self, cmd));
}

static float oneios_stream_base_after_gdc(id self, SEL cmd) {
  return oneios_graph_stream_base(self, oneios_original_stream_base_after_gdc(self, cmd));
}

static void oneios_install_stream_base_zoom(void) {
  Class stream = objc_getClass("BWFigVideoCaptureStream");
  if (!stream) return;
  @synchronized ((id)stream) {
    if (oneios_original_stream_base) return;
    Method base = class_getInstanceMethod(stream, sel_registerName("baseZoomFactor"));
    Method gdc = class_getInstanceMethod(stream, sel_registerName("baseZoomFactorAfterGDC"));
    const char *baseType = base ? method_getTypeEncoding(base) : NULL;
    const char *gdcType = gdc ? method_getTypeEncoding(gdc) : NULL;
    if (!baseType || !gdcType || strcmp(baseType, "f16@0:8") || strcmp(gdcType, "f16@0:8")) return;
    oneios_original_stream_base = (OneIOSStreamBaseZoom)method_getImplementation(base);
    oneios_original_stream_base_after_gdc = (OneIOSStreamBaseZoom)method_getImplementation(gdc);
    if (!oneios_original_stream_base || !oneios_original_stream_base_after_gdc) {
      oneios_original_stream_base = NULL;
      oneios_original_stream_base_after_gdc = NULL;
      return;
    }
    method_setImplementation(base, (IMP)oneios_stream_base);
    method_setImplementation(gdc, (IMP)oneios_stream_base_after_gdc);
  }
}

// A primary-stream change stalls still capture until BW receives a sample
// from the new source node. On our multiplexed stream that sample will
// always arrive on Back. Use the selector's client zoom before the scaler
// subtracts overscan, and leave the source node alone.
typedef id (*OneIOSSelectMaster)(id, SEL, id, id, float, BOOL, int, BOOL, id, id);
static OneIOSSelectMaster oneios_original_master;
static id oneios_select_master(id self, SEL cmd, id current, id stats, float zoom,
                               BOOL flash, int mode, BOOL stationary, id objects, id controls) {
  if (isfinite(zoom) && zoom > 0 && [@"PortTypeBack" isEqual:oneios_still_get(current, "portType")]) {
    int fd = -1;
    struct StreamState *st = oneios_lock_active_stream(&fd);
    if (st) {
      BOOL multiplex = st->physicalRole == ONEIOS_ROLE_WIDE && st->groupWideBase > 0;
      if (multiplex && st->clientZoom != zoom) {
        st->clientZoom = zoom;
        oneios_apply_rear_zoom_and_lens_locked(st, fd, zoom, st->groupWideBase);
      }
      oneios_unlock_active_stream(st);
      if (multiplex) return current;
    }
  }
  return oneios_original_master(self, cmd, current, stats, zoom, flash, mode, stationary, objects, controls);
}
static void oneios_install_transport_ports(void) {
  oneios_install_stream_base_zoom();
  Class selector = objc_getClass("BWBravoStreamSelector");
  if (selector) @synchronized ((id)selector) {
    SEL sel = sel_registerName("recommendMasterStreamUsingCurrentMasterStream:frameStatisticsByPortType:"
        "zoomFactor:isAutoFlashScene:digitalFlashMode:isStationary:detectedObjects:cameraControlsStatisticsMasterStream:");
    Method method = class_getInstanceMethod(selector, sel);
    const char *types = method ? method_getTypeEncoding(method) : NULL;
    if (!oneios_original_master && types && !strcmp(types, "@64@0:8@16@24f32B36i40B44@48@56")) {
      oneios_original_master = (OneIOSSelectMaster)method_getImplementation(method);
      if (oneios_original_master) method_setImplementation(method, (IMP)oneios_select_master);
    }
  }
  Class device = objc_getClass("BWFigVideoCaptureDevice");
  if (!device) return;
  @synchronized ((id)device) {
    if (oneios_original_ports) return;
    Method m = class_getInstanceMethod(device, sel_registerName("activePortTypes"));
    if (!m || method_getNumberOfArguments(m) != 2 || method_getTypeEncoding(m)[0] != '@') return;
    oneios_original_ports = (id (*)(id, SEL))method_getImplementation(m);
    if (oneios_original_ports) method_setImplementation(m, (IMP)oneios_transport_ports);
  }
}
