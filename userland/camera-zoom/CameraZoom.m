/* SPDX-License-Identifier: MIT */
#import <Foundation/Foundation.h>
#import <objc/runtime.h>
#import <mach-o/dyld.h>
#include <math.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

#include "camera_zoom_mapping.h"

typedef id (*ZoomPointsIMP)(id, SEL, id, id, id);
static ZoomPointsIMP originalZoomPoints;
static atomic_flag installLock = ATOMIC_FLAG_INIT;
static atomic_flag featureHookLock = ATOMIC_FLAG_INIT;

static BOOL supportedCameraProcess(void)
{
    return [NSBundle.mainBundle.bundleIdentifier isEqualToString:@"com.apple.camera"]
        && [NSProcessInfo.processInfo.processName isEqualToString:@"Camera"];
}

static BOOL numericValue(id item, double *value)
{
    if ([item isKindOfClass:NSNumber.class]) {
        *value = [item doubleValue];
        return isfinite(*value);
    }
    if (![item isKindOfClass:NSString.class]) return NO;
    const char *text = [(NSString *)item UTF8String];
    if (!text || !*text) return NO;
    char *end = NULL;
    double parsed = strtod(text, &end);
    if (end == text || *end != '\0' || !isfinite(parsed)) return NO;
    *value = parsed;
    return YES;
}

static id numericObject(double value, id prototype)
{
    if ([prototype isKindOfClass:NSString.class]) return [NSString stringWithFormat:@"%.15g", value];
    return @(value);
}

static BOOL mapRearPhotoArrays(id factors, id displayFactors, NSArray **mappedFactors, NSArray **mappedDisplayFactors)
{
    if (![factors isKindOfClass:NSArray.class] || ![displayFactors isKindOfClass:NSArray.class]
        || [(NSArray *)factors count] != 6 || [(NSArray *)displayFactors count] != 6) return NO;

    double inputFactors[6], inputDisplays[6], outputFactors[6], outputDisplays[6];
    for (NSUInteger i = 0; i < 6; ++i) {
        id factor = ((NSArray *)factors)[i];
        id display = ((NSArray *)displayFactors)[i];
        if (!numericValue(factor, &inputFactors[i]) || !numericValue(display, &inputDisplays[i])) return NO;
    }
    if (!oneios_camera_zoom_map_rear_photo(inputFactors, 6, inputDisplays, 6, outputFactors, outputDisplays)) {
        return NO;
    }

    NSMutableArray *factorArray = [NSMutableArray arrayWithCapacity:6];
    NSMutableArray *displayArray = [NSMutableArray arrayWithCapacity:6];
    for (NSUInteger i = 0; i < 6; ++i) {
        [factorArray addObject:numericObject(outputFactors[i], ((NSArray *)factors)[i])];
        [displayArray addObject:numericObject(outputDisplays[i], ((NSArray *)displayFactors)[i])];
    }
    *mappedFactors = factorArray;
    *mappedDisplayFactors = displayArray;
    return YES;
}

static id hookedZoomPoints(id self, SEL cmd, id factors, id displayFactors, id customLensGroup)
{
    NSArray *mappedFactors = nil;
    NSArray *mappedDisplayFactors = nil;
    BOOL mapped = mapRearPhotoArrays(factors, displayFactors, &mappedFactors, &mappedDisplayFactors);
    return originalZoomPoints(self, cmd,
                              mapped ? mappedFactors : factors,
                              mapped ? mappedDisplayFactors : displayFactors,
                              customLensGroup);
}

static BOOL hasFactoryEncoding(Method method)
{
    const char *encoding = method ? method_getTypeEncoding(method) : NULL;
    return encoding && strcmp(encoding, "@40@0:8@16@24@32") == 0;
}

static BOOL returnNO(id self, SEL cmd)
{
    (void)self;
    (void)cmd;
    return NO;
}

static void ignoreBoolSetter(id self, SEL cmd, BOOL value)
{
    (void)self;
    (void)cmd;
    (void)value;
}


static void installFalseBoolMethod(Class cls, SEL selector)
{
    Method method = class_getInstanceMethod(cls, selector);
    const char *encoding = method ? method_getTypeEncoding(method) : NULL;
    if (method && method_getNumberOfArguments(method) == 2 && encoding &&
        (encoding[0] == 'B' || encoding[0] == 'c') &&
        method_getImplementation(method) != (IMP)returnNO) {
        method_setImplementation(method, (IMP)returnNO);
    }
}

static void installNoopSetter(Class cls, SEL selector)
{
    Method method = class_getInstanceMethod(cls, selector);
    const char *encoding = method ? method_getTypeEncoding(method) : NULL;
    if (method && method_getNumberOfArguments(method) == 3 && encoding &&
        (encoding[0] == 'v' || encoding[0] == 'V') &&
        method_getImplementation(method) != (IMP)ignoreBoolSetter) {
        method_setImplementation(method, (IMP)ignoreBoolSetter);
    }
}


static void installCameraFeatureHooks(void)
{
    if (!NSClassFromString(@"CAMZoomPoint")) return;
    if (atomic_flag_test_and_set_explicit(&featureHookLock, memory_order_acquire)) return;
    static const char *const falseBoolSelectors[] = {
        "isAspectRatioCropSupported",
        "isSmartFramingSupported",
        "isSmartFramingAutoZoomSupported",
        "isSmartFramingAutoRotationSupported",
        "isCenterStageSupported",
        "centerStageSupported",
        "smartFramingAutoZoomEnabled",
        "smartFramingAutoRotationEnabled",
    };
    static const char *const noopSetters[] = {
        "setSmartFramingAutoZoomEnabled:",
        "setSmartFramingAutoRotationEnabled:",
    };
    int count = objc_getClassList(NULL, 0);
    if (count <= 0) return;
    Class *classes = (Class *)malloc(sizeof(Class) * (size_t)count);
    if (!classes) return;
    count = objc_getClassList(classes, count);
    for (int i = 0; i < count; ++i) {
        Class cls = classes[i];
        for (size_t j = 0; j < sizeof(falseBoolSelectors) / sizeof(falseBoolSelectors[0]); ++j) {
            installFalseBoolMethod(cls, sel_registerName(falseBoolSelectors[j]));
        }
        for (size_t j = 0; j < sizeof(noopSetters) / sizeof(noopSetters[0]); ++j) {
            installNoopSetter(cls, sel_registerName(noopSetters[j]));
        }
    }
    free(classes);
}

static void installCameraZoomFactory(const struct mach_header *header, intptr_t slide)
{
    (void)header;
    (void)slide;
    if (!supportedCameraProcess()) return;
    installCameraFeatureHooks();
    if (atomic_flag_test_and_set_explicit(&installLock, memory_order_acquire)) return;

    Class pointClass = NSClassFromString(@"CAMZoomPoint");
    SEL selector = sel_registerName("zoomPointsWithFactors:displayZoomFactors:customLensGroup:");
    Method method = pointClass ? class_getClassMethod(pointClass, selector) : NULL;
    if (hasFactoryEncoding(method) && method_getImplementation(method) != (IMP)hookedZoomPoints) {
        originalZoomPoints = (ZoomPointsIMP)method_setImplementation(method, (IMP)hookedZoomPoints);
    }
    atomic_flag_clear_explicit(&installLock, memory_order_release);
}

__attribute__((constructor))
static void initializeCameraZoom(void)
{
    if (supportedCameraProcess()) _dyld_register_func_for_add_image(installCameraZoomFactory);
}
