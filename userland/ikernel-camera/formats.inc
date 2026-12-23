// SPDX-License-Identifier: GPL-3.0-or-later
// Fig's named stream modes are sourced only from the loaded camera profile.
// StillImage always remains at the sensor dimensions; PrimaryScaler follows the
// selected profile mode. Included by build_ikernel_guest.rs after StreamState.
static NSArray *oneios_supported_formats(NSDictionary *formats, NSDictionary *deviceFormats, NSDictionary *presets,
                                         int stillWidth, int stillHeight, NSSet **outVideoNames,
                                         int *outFallbackWidth, int *outFallbackHeight, int *outFallbackFps) {
  if (outVideoNames) *outVideoNames = nil;
  __block int fallbackWidth = stillWidth > 1920 ? 1920 : stillWidth;
  __block int fallbackHeight = stillHeight > 1080 ? 1080 : stillHeight;
  __block int fallbackFps = 0;
  if (outFallbackWidth) *outFallbackWidth = fallbackWidth;
  if (outFallbackHeight) *outFallbackHeight = fallbackHeight;
  if (outFallbackFps) *outFallbackFps = 0;
  if (![formats isKindOfClass:[NSDictionary class]] || formats.count == 0) return @[];
  __block NSString *photoStreamName = nil;
  __block NSString *photoDeviceFormatName = nil;
  if ([presets isKindOfClass:[NSDictionary class]] && [deviceFormats isKindOfClass:[NSDictionary class]]) {
    [presets enumerateKeysAndObjectsUsingBlock:^(id preset, id value, BOOL *stop) {
      (void)stop;
      if (![preset isKindOfClass:[NSString class]] || ![value isKindOfClass:[NSDictionary class]] ||
          [(NSString *)preset rangeOfString:@"Photo" options:NSCaseInsensitiveSearch].location == NSNotFound) return;
      id deviceFormatName = value[@"DeviceFormat"];
      NSDictionary *deviceFormat = [deviceFormatName isKindOfClass:[NSString class]] ? deviceFormats[deviceFormatName] : nil;
      id streamName = [deviceFormat isKindOfClass:[NSDictionary class]] ? deviceFormat[@"CaptureStreamFormat"] : nil;
      if ([deviceFormatName isKindOfClass:[NSString class]] &&
          [streamName isKindOfClass:[NSString class]] && [formats[streamName] isKindOfClass:[NSDictionary class]]) {
        photoStreamName = streamName;
        photoDeviceFormatName = deviceFormatName;
      }
    }];
  }
  NSMutableSet *videoNames = [NSMutableSet set];
  if (photoStreamName && [deviceFormats isKindOfClass:[NSDictionary class]]) {
    for (id value in deviceFormats.allValues) {
      if (![value isKindOfClass:[NSDictionary class]]) continue;
      id name = value[@"CaptureStreamFormat"];
      if ([name isKindOfClass:[NSString class]] && [formats[name] isKindOfClass:[NSDictionary class]] &&
          ![name isEqualToString:photoStreamName]) [videoNames addObject:name];
    }
  }
  // Only legacy profiles share the sensor entry for every video preset. With
  // named modes, VGA can still share Photo and must not shrink its preview.
  if (photoStreamName && !videoNames.count && [presets isKindOfClass:[NSDictionary class]] &&
      [deviceFormats isKindOfClass:[NSDictionary class]]) {
    __block long long bestArea = -1;
    [presets enumerateKeysAndObjectsUsingBlock:^(id preset, id value, BOOL *stop) {
      (void)stop;
      if (![preset isKindOfClass:[NSString class]] || ![value isKindOfClass:[NSDictionary class]] ||
          [(NSString *)preset rangeOfString:@"Photo" options:NSCaseInsensitiveSearch].location != NSNotFound) return;
      id deviceFormatName = value[@"DeviceFormat"];
      NSDictionary *deviceFormat = [deviceFormatName isKindOfClass:[NSString class]] ? deviceFormats[deviceFormatName] : nil;
      id streamName = [deviceFormat isKindOfClass:[NSDictionary class]] ? deviceFormat[@"CaptureStreamFormat"] : nil;
      if (![deviceFormatName isKindOfClass:[NSString class]] ||
          ![streamName isKindOfClass:[NSString class]] || ![streamName isEqualToString:photoStreamName] ||
          [deviceFormatName isEqualToString:photoDeviceFormatName]) return;
      int width = [deviceFormat[@"Width"] intValue], height = [deviceFormat[@"Height"] intValue];
      if (width <= 0 || height <= 0 || width > 4096 || height > 3072) return;
      id rate = value[@"MaxFrameRate"] ?: deviceFormat[@"MaxFrameRateOverride"];
      int fps = [rate isKindOfClass:[NSNumber class]] ? [rate intValue] : 0;
      long long area = (long long)width * height;
      if (area > bestArea || (area == bestArea && fps > fallbackFps)) {
        bestArea = area;
        fallbackWidth = width;
        fallbackHeight = height;
        fallbackFps = fps;
      }
    }];
  }
  if (outFallbackWidth) *outFallbackWidth = fallbackWidth;
  if (outFallbackHeight) *outFallbackHeight = fallbackHeight;
  if (outFallbackFps) *outFallbackFps = fallbackFps;
  NSArray *names = [[formats allKeys] sortedArrayUsingSelector:@selector(compare:)];
  NSMutableArray *result = [NSMutableArray arrayWithCapacity:names.count];
  NSDictionary *stillOutput = @{
    @"NativeWidth" : @(stillWidth), @"NativeHeight" : @(stillHeight),
    @"SupportedPixelFormats" : @[ @0x34323076, @0x34323066 ]
  };
  for (id name in names) {
    id value = formats[name];
    if (![name isKindOfClass:[NSString class]] || ![value isKindOfClass:[NSDictionary class]]) continue;
    NSDictionary *entry = value;
    id widthValue = entry[@"SensorWidth"], heightValue = entry[@"SensorHeight"];
    if (![widthValue isKindOfClass:[NSNumber class]] || ![heightValue isKindOfClass:[NSNumber class]]) continue;
    int width = [widthValue intValue], height = [heightValue intValue];
    if (width <= 0 || height <= 0 || width > 4096 || height > 3072) continue;
    NSMutableDictionary *format = [NSMutableDictionary dictionaryWithCapacity:8];
    format[@"FormatName"] = name;
    format[@"SensorWidth"] = @(width);
    format[@"SensorHeight"] = @(height);
    // Fig matches the named sensor mode above. The continuous sample
    // description must instead match PrimaryScaler, including in Photo.
    BOOL videoMode = [videoNames containsObject:name];
    int previewWidth = videoMode ? width : fallbackWidth;
    int previewHeight = videoMode ? height : fallbackHeight;
    CMVideoFormatDescriptionRef description = NULL;
    if (CMVideoFormatDescriptionCreate(NULL, 0x34323066u, previewWidth, previewHeight, NULL, &description) == noErr &&
        description != NULL) {
      format[@"FormatDescription"] = (id)description;
      CFRelease(description);
    }
    format[@"VideoMinFrameRate"] = @2.0;
    format[@"VideoMaxIntegrationTime"] = @(1000000 / 15);
    id maxRate = entry[@"MaxFrameRate"];
    if ([maxRate isKindOfClass:[NSNumber class]] && [maxRate intValue] > 0) {
      format[@"VideoMaxFrameRate"] = maxRate;
    }
    NSDictionary *videoOutput = @{
      @"NativeWidth" : @(previewWidth), @"NativeHeight" : @(previewHeight),
      @"SupportedPixelFormats" : @[ @0x34323076, @0x34323066 ]
    };
    NSDictionary *rawOutput = @{
      @"NativeWidth" : @(width), @"NativeHeight" : @(height),
      @"SupportedPixelFormats" : @[ @0x62766338, @0x62786338, @0x62676734, @0x72676734,
                                     @0x67627234, @0x67726234, @0x62677032, @0x62703136,
                                     @0x34323066, @0x34323076 ]
    };
    NSDictionary *hueOutput = @{
      @"NativeWidth" : @(previewWidth), @"NativeHeight" : @(previewHeight),
      @"SupportedPixelFormats" : @[ @0x4c303038, @0x34323066, @0x34323076, @0x42475241 ]
    };
    format[@"SupportedOutputs"] = @{
      @"PrimaryScaler" : videoOutput,
      @"IntermediateTap" : videoOutput,
      @"SecondaryScaler" : videoOutput,
      @"Depth" : videoOutput,
      @"StillImage" : stillOutput,
      @"StillImageRaw" : rawOutput,
      @"Raw" : rawOutput,
      @"StillImageQuadra" : rawOutput,
      @"StillImageIntermediateTap" : stillOutput,
      @"HueMap" : hueOutput,
      @"FrontEndPyramidScale0" : videoOutput,
      @"FrontEndPyramidScale1" : videoOutput,
      @"SecureSurfaces" : videoOutput
    };
    format[@"SensorRawPixelFormat"] = @0x62766338;
    [result addObject:format];
  }
  if (outVideoNames) *outVideoNames = [videoNames copy];
  return [[result copy] autorelease];
}

static int oneios_default_format_index(NSArray *formats, NSSet *videoNames) {
  for (NSUInteger index = 0; index < formats.count; index++) {
    id value = formats[index];
    id name = [value isKindOfClass:[NSDictionary class]] ? value[@"FormatName"] : nil;
    if ([name isKindOfClass:[NSString class]] && [videoNames containsObject:name]) return (int)index;
  }
  return formats.count > 0 ? 0 : -1;
}

// Photo and Video can share the same NV12 transport. A pump draining
// after Stop cannot accept a new mode, even if its dimensions match.
static bool oneios_reuse_transport(bool pumping, int control, bool separateVideo, int width, int height, int fps,
                                   int nextWidth, int nextHeight, int nextFPS) {
  return pumping && control != 0 && width == nextWidth && height == nextHeight &&
         (!separateVideo || (fps > 0) == (nextFPS > 0)) &&
         (fps > 0 ? fps : 30) == (nextFPS > 0 ? nextFPS : 30);
}

static bool oneios_can_emit(uint64_t currentSession, uint64_t session, int control, bool outputsChanged) {
  return currentSession == session && control != 0 && !outputsChanged;
}

// Closing the duplicate control fd wakes the pump via shutdown. Retain the
// graph and let its one existing pump reopen after it releases the old pools.
// A real Stop cancels this handoff and advances session, even during open().
static int oneios_retire_transport_locked(struct StreamState *state) {
  if (!state->control || !state->pumping) return -1;
  int fd = state->control - 1;
  state->control = 0;
  state->hasStillOutput = false;
  state->formatRestartPending = true;
  return fd;
}

static bool oneios_restart_due_locked(const struct StreamState *state, uint64_t session) {
  return state->formatRestartPending && !state->pumping && !state->control && state->session == session;
}

static BOOL oneios_can_keep_transport_locked(const struct StreamState *state, int index) {
  if (index < 0 || (NSUInteger)index >= state->supportedFormats.count) return NO;
  if ((!state->pumping && state->control == 0) || index == state->formatIndex) return YES;
  NSDictionary *format = state->supportedFormats[(NSUInteger)index];
  NSDictionary *primary = format[@"SupportedOutputs"][@"PrimaryScaler"];
  int fps = [state->videoFormatNames containsObject:format[@"FormatName"]]
      ? [format[@"VideoMaxFrameRate"] intValue] : state->fallbackVideoFPS;
  return oneios_reuse_transport(state->pumping, state->control, state->separateVideoTransport,
                                state->wireWidth, state->wireHeight,
                                state->wireFPS, [primary[@"NativeWidth"] intValue],
                                [primary[@"NativeHeight"] intValue], fps);
}

// Fig writes one port at a time. Replace each supplied binding in full so
// a removed pool or handler cannot survive in that port. An empty map clears all.
static NSDictionary *oneios_update_outputs(NSDictionary *previous, NSDictionary *update) {
  if (!update.count || ![previous isKindOfClass:[NSDictionary class]]) return update;
  NSMutableDictionary *merged = [[previous mutableCopy] autorelease];
  for (id key in update) {
    id value = update[key];
    if (value == [NSNull null]) [merged removeObjectForKey:key];
    else merged[key] = value;
  }
  return merged;
}

static BOOL oneios_select_format_locked(struct StreamState *state, int index, int *retired) {
  if (retired) *retired = -1;
  if (index < 0 || (NSUInteger)index >= state->supportedFormats.count) return NO;
  if (state->pumping && index == state->formatIndex) return YES;
  NSDictionary *format = state->supportedFormats[(NSUInteger)index];
  NSNumber *width = format[@"SensorWidth"], *height = format[@"SensorHeight"];
  if (![width isKindOfClass:[NSNumber class]] || ![height isKindOfClass:[NSNumber class]]) return NO;
  if (state->control && !oneios_can_keep_transport_locked(state, index)) {
    if (!retired || !state->pumping) return NO;
    *retired = oneios_retire_transport_locked(state);
  }
  state->formatIndex = index;
  BOOL videoMode = [state->videoFormatNames containsObject:format[@"FormatName"]];
  BOOL preserveLegacyConfiguration = !videoMode && state->videoFormatNames.count == 0 &&
      state->fallbackVideoFPS > 0;
  state->videoWidth = videoMode ? [width intValue] : state->fallbackVideoWidth;
  state->videoHeight = videoMode ? [height intValue] : state->fallbackVideoHeight;
  NSNumber *rate = videoMode && [format[@"VideoMaxFrameRate"] isKindOfClass:[NSNumber class]]
      ? format[@"VideoMaxFrameRate"] : nil;
  state->videoFPS = rate ? [rate intValue] : state->fallbackVideoFPS;
  state->properties[@"FormatIndex"] = @(index);
  if (videoMode && state->videoFPS > 0) {
    state->properties[@"MinimumFrameRate"] = @(state->videoFPS);
    state->properties[@"MaximumFrameRate"] = @(state->videoFPS);
  } else if (state->videoFPS > 0) {
    if (!state->properties[@"MaximumFrameRate"]) state->properties[@"MaximumFrameRate"] = @(state->videoFPS);
  } else if (state->videoFormatNames.count > 0) {
    [state->properties removeObjectForKey:@"MinimumFrameRate"];
    [state->properties removeObjectForKey:@"MaximumFrameRate"];
  }
  // Compatible live switches keep Fig's pool sizes and bindings. It sends
  // updates for individual outputs separately as the graph changes.
  if (state->control) return YES;
  NSMutableDictionary *outputs = [state->properties[@"VideoOutputConfigurations"] isKindOfClass:[NSDictionary class]]
      ? [[state->properties[@"VideoOutputConfigurations"] mutableCopy] autorelease] : [NSMutableDictionary dictionary];
  for (NSString *key in @[@"PrimaryScaler", @"SecondaryScaler", @"IntermediateTap", @"Depth",
                          @"StillImageRaw", @"Raw", @"StillImageQuadra", @"StillImageIntermediateTap",
                          @"HueMap", @"FrontEndPyramidScale0", @"FrontEndPyramidScale1", @"SecureSurfaces"]) {
    NSMutableDictionary *config = [outputs[key] isKindOfClass:[NSDictionary class]]
        ? [[outputs[key] mutableCopy] autorelease] : [NSMutableDictionary dictionary];
    if (videoMode || !preserveLegacyConfiguration || ![config[@"Width"] isKindOfClass:[NSNumber class]])
      config[@"Width"] = @(state->videoWidth);
    if (videoMode || !preserveLegacyConfiguration || ![config[@"Height"] isKindOfClass:[NSNumber class]])
      config[@"Height"] = @(state->videoHeight);
    if (![config[@"PixelFormat"] isKindOfClass:[NSNumber class]]) config[@"PixelFormat"] = @0x34323066;
    outputs[key] = config;
  }
  NSMutableDictionary *still = [outputs[@"StillImage"] isKindOfClass:[NSDictionary class]]
      ? [[outputs[@"StillImage"] mutableCopy] autorelease] : [NSMutableDictionary dictionary];
  still[@"Width"] = @(state->width);
  still[@"Height"] = @(state->height);
  if (![still[@"PixelFormat"] isKindOfClass:[NSNumber class]]) still[@"PixelFormat"] = @0x34323066;
  outputs[@"StillImage"] = still;
  state->properties[@"VideoOutputConfigurations"] = outputs;
  return YES;
}

