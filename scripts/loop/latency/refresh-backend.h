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
    struct wl_event_loop *loop;
    uint64_t signalled;
    int fd;
    bool queued, signal_pending;
};

// Every counted refresh reaches tick listeners exactly once, in order.
static void signal_tick(struct scanout *scan)
{
    if (scan->api.output->msc == scan->signalled)
        return;
    scan->signalled = scan->api.output->msc;
    wl_signal_emit(&scan->tick, scan->api.output);
}

static void deferred_tick(void *data)
{
    struct scanout *scan = data;
    scan->signal_pending = false;
    signal_tick(scan);
}

// The kernel counts expirations even while GL or a client blocks the event loop.
// Never derive MSC from timestamps, calls to repaint, or completed frames.
static uint64_t read_refreshes(struct scanout *scan)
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

// For repaint: it can drain refreshes before their readiness event. Signal
// them right after it, never inside it, and never drop them.
static uint64_t consume_refreshes(struct scanout *scan)
{
    uint64_t n = read_refreshes(scan);
    if (n && !scan->signal_pending) {
        if (!wl_event_loop_add_idle(scan->loop, deferred_tick, scan))
            _exit(1);
        scan->signal_pending = true;
    }
    return n;
}

static long long ns(const struct timespec *t) { return t->tv_sec * 1000000000LL + t->tv_nsec; }

static void stamp_repaint(struct scanout *scan)
{
    struct weston_output *output = scan->api.output;
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t))
        _exit(1);
    scan->api.repaint_ns = ns(&t);
    scan->api.scheduled_ns = ns(&output->next_repaint);
    scan->api.intended_ns = ns(&output->next_present);
}

// Restart an idle repaint loop on the refresh grid, as DRM does from its last
// vblank; "now" would put each deadline after idle off the grid. Only Weston's
// schedule uses this time: it never counts a refresh (consuming one here would
// hide it from the tick listener) and never goes behind frame_time, which
// presented refreshes stamp at their later dispatch.
static void restart_on_grid(struct scanout *scan)
{
    struct weston_output *output = scan->api.output;
    struct timespec now;
    if (scan->queued || clock_gettime(CLOCK_MONOTONIC, &now))
        _exit(1);
    long long t = scan->api.origin_ns - scan->api.interval_ns;
    if (ns(&now) >= scan->api.origin_ns)
        t = scan->api.origin_ns +
            (ns(&now) - scan->api.origin_ns) / scan->api.interval_ns * scan->api.interval_ns;
    if (t < ns(&output->frame_time))
        t = ns(&output->frame_time);
    struct timespec stamp = {.tv_sec = t / 1000000000LL, .tv_nsec = t % 1000000000LL};
    weston_output_finish_frame(output, &stamp, WP_PRESENTATION_FEEDBACK_INVALID);
}

static int refresh_event(int fd, uint32_t mask, void *data)
{
    struct scanout *scan = data;
    struct weston_output *output = scan->api.output;
    uint64_t n = read_refreshes(scan);
    if (!n) {
        signal_tick(scan); // A repaint may already have drained this event.
        return 0;
    }
    if (scan->queued) {
        struct timespec stamp;
        scan->queued = false;
        // Latch now, never backdate a late dispatch to an earlier expiration.
        weston_compositor_read_presentation_clock(output->compositor, &stamp);
        weston_output_finish_frame(output, &stamp, 0);
    } else {
        scan->api.idle += n;
    }
    signal_tick(scan);
    return 0;
}

static void start_scanout(struct scanout *scan, struct weston_output *output,
                          struct wl_event_loop *loop)
{
    long period = millihz_to_nsec(output->current_mode->refresh);
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now))
        _exit(1);
    long long origin = ns(&now) + period;
    struct itimerspec timing = {
        .it_interval.tv_nsec = period,
        .it_value = {.tv_sec = origin / 1000000000LL, .tv_nsec = origin % 1000000000LL},
    };
    scan->api.output = output;
    scan->api.tick = &scan->tick;
    scan->api.origin_ns = origin;
    scan->api.origin_msc = output->msc;
    scan->signalled = output->msc;
    scan->loop = loop;
    wl_signal_init(&scan->tick);
    scan->fd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC | TFD_NONBLOCK);
    if (scan->fd < 0 || timerfd_settime(scan->fd, TFD_TIMER_ABSTIME, &timing, NULL) < 0)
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
