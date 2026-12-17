// Included in Weston 15.0.1's headless.c instead of its repaint-armed timer.
// This backend has one always-on, fixed-rate virtual output for its lifetime.
#include <errno.h>
#include <sys/timerfd.h>
#include <unistd.h>
#include "refresh.h"

struct scanout {
    struct nina_refresh api;
    struct wl_signal tick;
    struct wl_event_source *source;
    int fd;
    bool queued;
};

// The kernel counts expirations even while GL or a client blocks the event loop.
// Never derive MSC from timestamps, calls to repaint, or completed frames.
static uint64_t consume_refreshes(struct scanout *scan)
{
    uint64_t n;
    ssize_t len;
    do {
        len = read(scan->fd, &n, sizeof n);
    } while (len < 0 && errno == EINTR);
    if (len < 0 && errno == EAGAIN)
        return 0;
    if (len != sizeof n || !n)
        _exit(1);
    scan->api.output->msc += n;
    return n;
}

static int refresh_event(int fd, uint32_t mask, void *data)
{
    struct scanout *scan = data;
    struct weston_output *output = scan->api.output;
    uint64_t n = consume_refreshes(scan);
    if (!n)
        return 0; // A repaint may already have drained this readiness event.
    if (scan->queued) {
        struct timespec stamp;
        scan->queued = false;
        // Latch now, never backdate a late dispatch to an earlier expiration.
        weston_compositor_read_presentation_clock(output->compositor, &stamp);
        weston_output_finish_frame(output, &stamp, 0);
    } else {
        scan->api.idle += n;
    }
    wl_signal_emit(&scan->tick, output);
    return 0;
}

static void start_scanout(struct scanout *scan, struct weston_output *output,
                          struct wl_event_loop *loop)
{
    long period = millihz_to_nsec(output->current_mode->refresh);
    struct itimerspec timing = {.it_interval.tv_nsec = period, .it_value.tv_nsec = period};
    scan->api.output = output;
    scan->api.tick = &scan->tick;
    wl_signal_init(&scan->tick);
    scan->fd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC | TFD_NONBLOCK);
    if (scan->fd < 0 || timerfd_settime(scan->fd, 0, &timing, NULL) < 0)
        _exit(1);
    if (timerfd_gettime(scan->fd, &timing) < 0 || timing.it_interval.tv_sec != 0 ||
        timing.it_interval.tv_nsec != period)
        _exit(1);
    scan->api.interval_ns = timing.it_interval.tv_nsec;
    scan->source = wl_event_loop_add_fd(loop, scan->fd, WL_EVENT_READABLE, refresh_event, scan);
    if (!scan->source || weston_plugin_api_register(output->compositor, NINA_REFRESH_API,
                                                    &scan->api, sizeof scan->api) < 0)
        _exit(1);
}

static void stop_scanout(struct scanout *scan)
{
    wl_event_source_remove(scan->source);
    close(scan->fd);
}
