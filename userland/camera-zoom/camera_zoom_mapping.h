/* SPDX-License-Identifier: MIT */
#ifndef ONEIOS_CAMERA_ZOOM_MAPPING_H
#define ONEIOS_CAMERA_ZOOM_MAPPING_H

#include <stdbool.h>
#include <stddef.h>

/* Match only the observed 24B156 rear-photo six-stop layout. */
bool oneios_camera_zoom_map_rear_photo(const double *factors, size_t factor_count,
                                       const double *display_factors, size_t display_count,
                                       double mapped_factors[6], double mapped_display_factors[6]);

#endif
