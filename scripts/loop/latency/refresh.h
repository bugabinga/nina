// Shared only by the private headless output and its in-process probe.
#pragma once
#include <libweston/plugin-registry.h>

#define NINA_REFRESH_API "nina_headless_refresh_v1"

struct nina_refresh {
    struct weston_output *output;
    struct wl_signal *tick;
    long interval_ns;
    uint64_t idle;
    uint64_t during_paint;
};
