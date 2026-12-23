// SPDX-License-Identifier: Apache-2.0
// From crisazas/OneOS ios/crosvm/build.sh (732c97e), by Cris (crisazas). oneios-tool build gunyah crosvm.
#ifndef _ONEOS_LOG_LOG_H_
#define _ONEOS_LOG_LOG_H_
#include <android/log.h>
#ifndef LOG_TAG
#define LOG_TAG "virglrenderer"
#endif
#define LOG_PRI(prio, tag, ...) __android_log_print(prio, tag, __VA_ARGS__)
#define ALOGI(...) __android_log_print(ANDROID_LOG_INFO,  LOG_TAG, __VA_ARGS__)
#define ALOGW(...) __android_log_print(ANDROID_LOG_WARN,  LOG_TAG, __VA_ARGS__)
#define ALOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)
#define ALOGD(...) __android_log_print(ANDROID_LOG_DEBUG, LOG_TAG, __VA_ARGS__)
#define ALOGV(...) __android_log_print(ANDROID_LOG_VERBOSE, LOG_TAG, __VA_ARGS__)
#endif
