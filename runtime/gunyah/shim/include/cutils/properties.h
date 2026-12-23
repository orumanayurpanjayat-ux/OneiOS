// SPDX-License-Identifier: Apache-2.0
// From crisazas/OneOS ios/crosvm/build.sh (732c97e), by Cris (crisazas). oneios-tool build gunyah crosvm.
#ifndef _ONEOS_CUTILS_PROPERTIES_H_
#define _ONEOS_CUTILS_PROPERTIES_H_
#include <string.h>
#include <sys/system_properties.h>
#define PROPERTY_VALUE_MAX PROP_VALUE_MAX
#define PROPERTY_KEY_MAX   PROP_NAME_MAX
static inline int property_get(const char *key, char *value, const char *default_value) {
    int len = __system_property_get(key, value);
    if (len > 0) return len;
    if (default_value) {
        strncpy(value, default_value, PROPERTY_VALUE_MAX - 1);
        value[PROPERTY_VALUE_MAX - 1] = '\0';
        return (int)strlen(value);
    }
    value[0] = '\0';
    return 0;
}
#endif
