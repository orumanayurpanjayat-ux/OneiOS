// SPDX-License-Identifier: GPL-3.0-or-later
// Let Apple's RAW decoder develop the original mosaic. Only select framing
// after the system filter, without overriding the decoder's imaging defaults.
#import <CoreImage/CoreImage.h>

static uint8_t oneios_system_render(NSData *dng, const uint8_t *metadata,
                                   CVPixelBufferRef pixel) {
  @autoreleasepool {
    @try {
      CIRAWFilter *decoder = [CIRAWFilter filterWithImageData:dng identifierHint:@"com.adobe.raw-image"];
      CIImage *image = decoder.outputImage;
      uint8_t status = 3;
      if (!image) {
        // Some OS builds only offer their generic DNG reader. There is
        // a single full-size CFA image in this container and no thumbnail.
        image = [CIImage imageWithData:dng options:@{ kCIImageApplyOrientationProperty: @YES }];
        status = 4;
      }
      if (!image) return 0;
      CGRect extent = image.extent;
      CGFloat width = CVPixelBufferGetWidth(pixel), height = CVPixelBufferGetHeight(pixel);
      float zoom = raw_float(metadata+120);
      if (!(extent.size.width > 0 && extent.size.width <= 4096 &&
            extent.size.height > 0 && extent.size.height <= 4096 &&
            zoom >= 1 && zoom <= 100 && width > 0 && height > 0)) return 0;
      CGFloat scale = fmax(width/extent.size.width, height/extent.size.height) * zoom;
      CGAffineTransform framing = CGAffineTransformMake(scale, 0, 0, scale,
          width/2 - CGRectGetMidX(extent)*scale, height/2 - CGRectGetMidY(extent)*scale);
      image = [[image imageByApplyingTransform:framing] imageByCroppingToRect:CGRectMake(0,0,width,height)];
      // Keep the pixel buffer unlocked until the system render completes.
      // The software context does not require an Apple GPU or Neural Engine.
      static CIContext *context;
      static dispatch_once_t once;
      dispatch_once(&once, ^{
        context = [[CIContext contextWithOptions:@{kCIContextUseSoftwareRenderer: @YES,
                                                    kCIContextCacheIntermediates: @NO}] retain];
      });
      CIRenderDestination *dst = [[[CIRenderDestination alloc] initWithPixelBuffer:pixel] autorelease];
      if (!dst || !context) return 0;
      dst.flipped = YES;
      NSError *error = nil;
      CIRenderTask *task = [context startTaskToRender:image toDestination:dst error:&error];
      if (task && [task waitUntilCompletedAndReturnError:&error]) return status;
      return 0;
    } @catch (NSException *exception) {
      return 0;
    }
  }
}
