// SPDX-License-Identifier: GPL-3.0-or-later
// Standalone host test: clang formats_test.m -framework Foundation -framework CoreMedia
#import <Foundation/Foundation.h>
#import <CoreMedia/CoreMedia.h>
#include <assert.h>

struct StreamState {
  NSArray *supportedFormats;
  NSSet *videoFormatNames;
  NSMutableDictionary *properties;
  int width, height, fallbackVideoWidth, fallbackVideoHeight, fallbackVideoFPS;
  int formatIndex, videoWidth, videoHeight, videoFPS;
  int wireWidth, wireHeight, wireFPS;
  int control;
  BOOL pumping;
  bool separateVideoTransport, hasStillOutput, formatRestartPending;
  uint64_t session;
};
#include "formats.inc"

static NSDictionary *mode(int width, int height, int fps) {
  return @{@"SensorWidth": @(width), @"SensorHeight": @(height), @"MaxFrameRate": @(fps)};
}

static void test_all_named_modes_and_lower_rate(void) {
  NSDictionary *formats = @{
    @"4000x3000": mode(4000, 3000, 30),
    @"720p24": mode(1280, 720, 24), @"720p30": mode(1280, 720, 30), @"720p60": mode(1280, 720, 60),
    @"1080p24": mode(1920, 1080, 24), @"1080p30": mode(1920, 1080, 30), @"1080p60": mode(1920, 1080, 60),
    @"2160p24": mode(3840, 2160, 24), @"2160p30": mode(3840, 2160, 30), @"2160p60": mode(3840, 2160, 60)
  };
  NSMutableDictionary *deviceFormats = [NSMutableDictionary dictionaryWithObject:
      @{@"CaptureStreamFormat": @"4000x3000"} forKey:@"Photo"];
  for (NSString *name in @[@"720p24", @"720p30", @"720p60", @"1080p24", @"1080p30", @"1080p60",
                            @"2160p24", @"2160p30", @"2160p60"])
    deviceFormats[name] = @{@"CaptureStreamFormat": name};
  NSDictionary *presets = @{@"AVCaptureSessionPresetPhoto": @{@"DeviceFormat": @"Photo"}};
  NSSet *videoNames = nil;
  int fallbackWidth, fallbackHeight, fallbackFps;
  NSArray *supported = oneios_supported_formats(formats, deviceFormats, presets, 4000, 3000, &videoNames,
                                                  &fallbackWidth, &fallbackHeight, &fallbackFps);
  assert(supported.count == 10);
  assert(videoNames.count == 9);

  // Every advertised 720p/1080p/4K rate maps to its actual dimensions and rate.
  for (NSString *name in @[@"720p24", @"720p30", @"720p60", @"1080p24", @"1080p30", @"1080p60",
                            @"2160p24", @"2160p30", @"2160p60"]) {
    NSUInteger modeIndex = [supported indexOfObjectPassingTest:^BOOL(NSDictionary *format, NSUInteger idx, BOOL *stop) {
      (void)idx; (void)stop;
      return [format[@"FormatName"] isEqualToString:name];
    }];
    assert(modeIndex != NSNotFound);
    NSDictionary *format = supported[modeIndex];
    int expectedWidth = [name hasPrefix:@"720p"] ? 1280 : ([name hasPrefix:@"1080p"] ? 1920 : 3840);
    int expectedHeight = [name hasPrefix:@"720p"] ? 720 : ([name hasPrefix:@"1080p"] ? 1080 : 2160);
    int expectedFps = [[name substringFromIndex:name.length - 2] intValue];
    assert([format[@"SensorWidth"] intValue] == expectedWidth);
    assert([format[@"SensorHeight"] intValue] == expectedHeight);
    CMVideoFormatDescriptionRef description = (CMVideoFormatDescriptionRef)format[@"FormatDescription"];
    assert(description != NULL);
    assert(CMVideoFormatDescriptionGetDimensions(description).width == expectedWidth);
    assert(CMVideoFormatDescriptionGetDimensions(description).height == expectedHeight);
    assert([format[@"VideoMinFrameRate"] doubleValue] == 2.0);
    assert([format[@"VideoMaxFrameRate"] intValue] == expectedFps);
    assert([format[@"VideoMaxIntegrationTime"] intValue] == 1000000 / 15);
  }

  struct StreamState state = {.supportedFormats = supported, .videoFormatNames = videoNames,
                              .fallbackVideoWidth = fallbackWidth, .fallbackVideoHeight = fallbackHeight,
                              .fallbackVideoFPS = fallbackFps, .properties = [NSMutableDictionary dictionary],
                              .width = 4000, .height = 3000};
  NSUInteger index = NSNotFound;
  for (NSUInteger i = 0; i < supported.count; i++)
    if ([supported[i][@"FormatName"] isEqual:@"720p24"]) index = i;
  assert(index != NSNotFound && oneios_select_format_locked(&state, (int)index, NULL));
  assert(state.formatIndex == (int)index && state.videoWidth == 1280 && state.videoHeight == 720 && state.videoFPS == 24);
  assert([state.properties[@"MinimumFrameRate"] intValue] == 24);
  assert([state.properties[@"MaximumFrameRate"] intValue] == 24);
  NSDictionary *outputs = state.properties[@"VideoOutputConfigurations"];
  assert([outputs[@"PrimaryScaler"][@"Width"] intValue] == 1280);
  assert([outputs[@"PrimaryScaler"][@"Height"] intValue] == 720);
  assert([outputs[@"StillImage"][@"Width"] intValue] == 4000);
  assert([outputs[@"StillImage"][@"Height"] intValue] == 3000);
  NSUInteger photoIndex = NSNotFound;
  for (NSUInteger i = 0; i < supported.count; i++)
    if ([supported[i][@"FormatName"] isEqual:@"4000x3000"]) photoIndex = i;
  assert(photoIndex != NSNotFound);
  NSDictionary *photoFormat = supported[photoIndex];
  CMVideoFormatDescriptionRef photoDescription = (CMVideoFormatDescriptionRef)photoFormat[@"FormatDescription"];
  assert(photoDescription != NULL);
  assert(CMVideoFormatDescriptionGetDimensions(photoDescription).width == fallbackWidth);
  assert(CMVideoFormatDescriptionGetDimensions(photoDescription).height == fallbackHeight);
  assert([photoFormat[@"VideoMinFrameRate"] doubleValue] == 2.0);
  assert([photoFormat[@"VideoMaxFrameRate"] intValue] == 30);
  assert([photoFormat[@"VideoMaxIntegrationTime"] intValue] == 1000000 / 15);
  assert(oneios_select_format_locked(&state, (int)photoIndex, NULL));
  NSDictionary *photoOutputs = state.properties[@"VideoOutputConfigurations"];
  assert(state.videoWidth == fallbackWidth && state.videoHeight == fallbackHeight);
  assert([photoOutputs[@"PrimaryScaler"][@"Width"] intValue] == fallbackWidth);
  assert([photoOutputs[@"PrimaryScaler"][@"Height"] intValue] == fallbackHeight);
  assert([photoOutputs[@"StillImage"][@"Width"] intValue] == 4000);
  assert([photoOutputs[@"StillImage"][@"Height"] intValue] == 3000);
  assert(state.properties[@"MinimumFrameRate"] == nil && state.properties[@"MaximumFrameRate"] == nil);
  state.control = 3;
  state.pumping = YES;
  state.session = 8;
  int retired;
  assert(oneios_select_format_locked(&state, (int)photoIndex, &retired));
  assert(retired == -1 && state.control == 3);
  assert(!oneios_select_format_locked(&state, -1, &retired));
  assert(state.formatIndex == (int)photoIndex && state.control == 3);
  assert(oneios_select_format_locked(&state, (int)index, &retired));
  assert(retired == 2 && state.control == 0 && state.formatRestartPending);
  assert(!oneios_can_emit(8, 8, state.control, false));
  assert(!oneios_restart_due_locked(&state, 8));
  NSDictionary *videoOutputs = state.properties[@"VideoOutputConfigurations"];
  assert([videoOutputs[@"PrimaryScaler"][@"Width"] intValue] == 1280);
  assert([videoOutputs[@"PrimaryScaler"][@"Height"] intValue] == 720);
  assert([videoOutputs[@"StillImage"][@"Width"] intValue] == 4000);
  // More writes while the pump drains replace the requested mode without
  // starting another connection or letting the previous session deliver.
  assert(oneios_select_format_locked(&state, (int)photoIndex, &retired));
  assert(retired == -1 && state.formatIndex == (int)photoIndex);
  assert(state.videoWidth == fallbackWidth && state.videoHeight == fallbackHeight);
  state.pumping = NO;
  assert(oneios_restart_due_locked(&state, 8));
  state.session++;
  assert(!oneios_restart_due_locked(&state, 8));
  [videoNames release];
}

static void test_fold5_graph(int width, int height) {
  NSDictionary *formats = @{@"Photo": mode(width, height, 30), @"1080p30": mode(1920, 1080, 30)};
  NSDictionary *devices = @{
    @"Photo": @{@"CaptureStreamFormat": @"Photo"},
    @"1080p30": @{@"CaptureStreamFormat": @"1080p30"},
    @"VGA": @{@"CaptureStreamFormat": @"Photo", @"Width": @640, @"Height": @480}
  };
  NSDictionary *presets = @{
    @"AVCaptureSessionPresetPhoto": @{@"DeviceFormat": @"Photo"},
    @"AVCaptureSessionPresetHigh": @{@"DeviceFormat": @"1080p30"},
    @"AVCaptureSessionPreset640x480": @{@"DeviceFormat": @"VGA", @"MaxFrameRate": @30}
  };
  struct StreamState state = {.width = width, .height = height, .properties = [NSMutableDictionary dictionary]};
  state.supportedFormats = oneios_supported_formats(formats, devices, presets, width, height, &state.videoFormatNames,
      &state.fallbackVideoWidth, &state.fallbackVideoHeight, &state.fallbackVideoFPS);
  assert(state.supportedFormats.count == 2);
  int video = oneios_default_format_index(state.supportedFormats, state.videoFormatNames);
  assert(video == 0);
  int photo = 1;
  assert(oneios_select_format_locked(&state, photo, NULL));
  state.wireWidth = state.videoWidth;
  state.wireHeight = state.videoHeight;
  state.control = 4;
  state.pumping = YES;
  for (NSNumber *index in @[@(video), @(photo)]) {
    assert(oneios_can_keep_transport_locked(&state, index.intValue));
    assert(oneios_select_format_locked(&state, index.intValue, NULL));
    NSDictionary *entry = state.supportedFormats[index.unsignedIntegerValue];
    CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions((CMVideoFormatDescriptionRef)entry[@"FormatDescription"]);
    assert(dims.width == 1920 && dims.height == 1080);
    assert(state.videoWidth == 1920 && state.videoHeight == 1080);
    NSDictionary *outputs = state.properties[@"VideoOutputConfigurations"];
    assert([outputs[@"StillImage"][@"Width"] intValue] == width);
    assert([outputs[@"StillImage"][@"Height"] intValue] == height);
    assert([entry[@"SupportedOutputs"][@"StillImage"][@"NativeWidth"] intValue] == width);
  }
  NSDictionary *graph = @{@"PrimaryScaler": @1, @"IntermediateTap": @2};
  graph = oneios_update_outputs(graph, @{@"SecondaryScaler": @3});
  assert(graph.count == 3 && [graph[@"PrimaryScaler"] intValue] == 1);
  graph = oneios_update_outputs(graph, @{@"IntermediateTap": [NSNull null]});
  assert(graph.count == 2 && !graph[@"IntermediateTap"]);
  assert(oneios_update_outputs(graph, @{}).count == 0);
  // On the S26 Ultra, Photo uses a 4:3 HAL stream even when the same
  // 1920x1080 wire size is used for fixed-rate video.
  state.separateVideoTransport = true;
  int retired;
  assert(oneios_select_format_locked(&state, video, &retired));
  assert(retired == 3 && state.formatRestartPending && state.videoFPS == 30);
  assert(!oneios_can_emit(2, 1, state.control, false));
  state.pumping = NO;
  assert(oneios_can_keep_transport_locked(&state, video));
  [state.videoFormatNames release];
}

static void test_legacy_photo_key_uses_video_preset_fallback(void) {
  NSDictionary *formats = @{@"4000x3000": mode(4000, 3000, 30)};
  NSDictionary *deviceFormats = @{
    @"Photo": @{@"CaptureStreamFormat": @"4000x3000", @"Width": @4000, @"Height": @3000},
    @"1080p30": @{@"CaptureStreamFormat": @"4000x3000", @"Width": @1920, @"Height": @1080,
                   @"MaxFrameRateOverride": @30},
    @"720p30": @{@"CaptureStreamFormat": @"4000x3000", @"Width": @1280, @"Height": @720,
                  @"MaxFrameRateOverride": @30}
  };
  NSDictionary *presets = @{
    @"AVCaptureSessionPresetPhoto": @{@"DeviceFormat": @"Photo"},
    @"AVCaptureSessionPreset1920x1080": @{@"DeviceFormat": @"1080p30", @"MinFrameRate": @30, @"MaxFrameRate": @30},
    @"AVCaptureSessionPreset1280x720": @{@"DeviceFormat": @"720p30", @"MinFrameRate": @24, @"MaxFrameRate": @24}
  };
  NSSet *videoNames = nil;
  int fallbackWidth, fallbackHeight, fallbackFps;
  NSArray *supported = oneios_supported_formats(formats, deviceFormats, presets, 4000, 3000, &videoNames,
                                                  &fallbackWidth, &fallbackHeight, &fallbackFps);
  assert(supported.count == 1 && videoNames.count == 0);
  assert(fallbackWidth == 1920 && fallbackHeight == 1080 && fallbackFps == 30);
  NSDictionary *output = supported[0][@"SupportedOutputs"][@"PrimaryScaler"];
  assert([output[@"NativeWidth"] intValue] == 1920 && [output[@"NativeHeight"] intValue] == 1080);

  struct StreamState state = {.supportedFormats = supported, .videoFormatNames = videoNames,
                              .fallbackVideoWidth = fallbackWidth, .fallbackVideoHeight = fallbackHeight,
                              .fallbackVideoFPS = fallbackFps, .properties = [NSMutableDictionary dictionary],
                              .width = 4000, .height = 3000};
  assert(oneios_select_format_locked(&state, 0, NULL));
  assert(state.videoWidth == 1920 && state.videoHeight == 1080 && state.videoFPS == 30);
  assert(state.width == 4000 && state.height == 3000);
  assert(state.properties[@"MinimumFrameRate"] == nil);
  assert([state.properties[@"MaximumFrameRate"] intValue] == 30);
  state.properties[@"VideoOutputConfigurations"] = @{
    @"PrimaryScaler": @{@"Width": @1280, @"Height": @720, @"PixelFormat": @0x34323066},
    @"StillImage": @{@"Width": @4000, @"Height": @3000, @"PixelFormat": @0x34323066}
  };
  state.properties[@"MinimumFrameRate"] = @24;
  state.properties[@"MaximumFrameRate"] = @24;
  assert(oneios_select_format_locked(&state, 0, NULL));
  NSDictionary *selectedOutputs = state.properties[@"VideoOutputConfigurations"];
  assert([selectedOutputs[@"PrimaryScaler"][@"Width"] intValue] == 1280);
  assert([selectedOutputs[@"PrimaryScaler"][@"Height"] intValue] == 720);
  assert([state.properties[@"MinimumFrameRate"] intValue] == 24);
  assert([state.properties[@"MaximumFrameRate"] intValue] == 24);
}

int main(void) {
  @autoreleasepool {
    test_all_named_modes_and_lower_rate();
    test_fold5_graph(3648, 2736);
    test_fold5_graph(4080, 3060);
    test_legacy_photo_key_uses_video_preset_fallback();
  }
  return 0;
}
