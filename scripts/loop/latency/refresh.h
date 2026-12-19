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
    // All CLOCK_MONOTONIC ns. The last repaint started at repaint_ns: client
    // commits processed before it are in that frame, later ones are not (one
    // event loop). Weston scheduled it at scheduled_ns to present at intended_ns.
    long long repaint_ns, scheduled_ns, intended_ns;
    // Kernel refresh grid: refresh origin_msc + 1 expired at origin_ns.
    long long origin_ns;
    uint64_t origin_msc;
};
