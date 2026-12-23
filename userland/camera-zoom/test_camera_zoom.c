/* SPDX-License-Identifier: MIT */
#include "camera_zoom_mapping.h"

#include <assert.h>
#include <math.h>

int main(void)
{
    const double rear_factors[] = {1, 2, 4, 8, 16, 80};
    const double rear_display[] = {0.5, 1, 2, 4, 8, 40};
    double factors[6] = {0};
    double displays[6] = {0};

    assert(oneios_camera_zoom_map_rear_photo(rear_factors, 6, rear_display, 6, factors, displays));
    const double expected_factors[] = {1.2, 2, 4, 6, 10, 20};
    const double expected_displays[] = {0.6, 1, 2, 3, 5, 10};
    for (unsigned i = 0; i < 6; ++i) {
        assert(fabs(factors[i] - expected_factors[i]) < 1e-9);
        assert(fabs(displays[i] - expected_displays[i]) < 1e-9);
    }

    /* 4K120 video's three-stop array must pass through untouched. */
    const double video_factors[] = {1, 2, 3};
    const double video_displays[] = {1, 2, 3};
    assert(!oneios_camera_zoom_map_rear_photo(video_factors, 3, video_displays, 3, factors, displays));

    /* Similar-looking but unobserved layouts fail closed without touching outputs. */
    const double wrong_factors[] = {1, 2, 3, 8, 16, 80};
    for (unsigned i = 0; i < 6; ++i) factors[i] = displays[i] = -99;
    assert(!oneios_camera_zoom_map_rear_photo(wrong_factors, 6, rear_display, 6, factors, displays));
    for (unsigned i = 0; i < 6; ++i) assert(factors[i] == -99 && displays[i] == -99);
    return 0;
}
