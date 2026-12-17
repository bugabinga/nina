// Weston 15 module. Only opaque IDs, timings and equality results leave Weston.
#include <weston.h>
#include <libweston/libweston.h>
#include <linux/input-event-codes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int channel, applied;
static struct wl_client *clock_client;
static struct weston_compositor *compositor;
static struct weston_surface *surface;
static struct wl_client *client;
static struct wl_listener commit, repaint;
static uint32_t requested;
static int phase;
static int width, height;
static size_t size;
static uint32_t *pixels, *templates[2];
static struct wl_list pending;

struct frame {
    struct wl_list link;
    uint32_t id;
    int pattern, outcome;
    bool sampled;
    long long time;
};

static void fail(const char *reason)
{
    dprintf(channel, "error %s\n", reason);
    _exit(1);
}

static long long now(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t))
        fail("clock");
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static void snapshot(void *buffer)
{
    int w, h;
    weston_surface_get_content_size(surface, &w, &h);
    if (w != width || h != height || weston_surface_copy_content(surface, buffer, size, 0, 0, w, h))
        fail("surface-readback");
}

static void committed(struct wl_listener *listener, void *data)
{
    long long timestamp = now();
    if (!requested)
        fail("commit-without-feedback");
    struct frame *f = calloc(1, sizeof *f);
    if (!f)
        fail("allocation");
    f->id = requested;
    requested = 0;
    f->time = timestamp;
    // A single outstanding edit: the fixture appends its verified sequence
    // before returning to Nvim. A marker alone never identifies the image.
    char marker[2];
    f->outcome = -1;
    if (pread(applied, marker, sizeof marker, phase * 2) == 2 && marker[0] == '0' + phase &&
        marker[1] == '\n')
        f->outcome = phase;
    wl_list_insert(&pending, &f->link);
}

// commit_signal can still expose the previous GL texture. Sample the newest
// commit after the renderer has painted it, never at feedback delivery (a
// subsequent buffer may already be attached then). Only presented counts.
static void painted(struct wl_listener *listener, void *data)
{
    if (wl_list_empty(&pending))
        return;
    struct frame *f = wl_container_of(pending.next, f, link);
    if (f->sampled)
        return;
    f->sampled = true;
    snapshot(pixels);
    f->pattern = -1;
    for (int i = 0; i < 2; i++)
        if (templates[i] && !memcmp(templates[i], pixels, size))
            f->pattern = i;
}

static void protocol(void *data, enum wl_protocol_logger_type direction,
                     const struct wl_protocol_logger_message *msg)
{
    struct wl_resource *r = msg->resource;
    const char *type = wl_resource_get_class(r), *event = msg->message->name;
    const union wl_argument *a = msg->arguments;
    if (!strcmp(type, "wp_presentation") && !strcmp(event, "clock_id")) {
        if (a[0].u != CLOCK_MONOTONIC)
            fail("feedback-clock");
        clock_client = wl_resource_get_client(r);
    }
    if (!client || wl_resource_get_client(r) != client)
        return;
    if (!strcmp(type, "wl_keyboard") && !strcmp(event, "key")) {
        if (a[2].u != KEY_X)
            fail("unexpected-input");
        if (a[3].u == WL_KEYBOARD_KEY_STATE_PRESSED)
            dprintf(channel, "input %d %lld\n", phase, now());
    }
    if (!strcmp(type, "wp_presentation") && !strcmp(event, "feedback") &&
        (struct wl_resource *)a[0].o == surface->resource) {
        if (requested)
            fail("ambiguous-feedback");
        requested = a[1].n;
    }
    if (strcmp(type, "wp_presentation_feedback") || !strcmp(event, "sync_output"))
        return;
    struct frame *f;
    wl_list_for_each(f, &pending, link)
    {
        if (f->id != wl_resource_get_id(r))
            continue;
        if (!strcmp(event, "presented")) {
            if (!f->sampled)
                fail("presented-without-readback");
            uint64_t sec = ((uint64_t)a[0].u << 32) | a[1].u;
            uint64_t msc = ((uint64_t)a[4].u << 32) | a[5].u;
            dprintf(channel, "presented %d %d %lld %llu %u %llu\n", f->outcome, f->pattern, f->time,
                    sec * 1000000000ULL + a[2].u, a[3].u, (unsigned long long)msc);
        } else if (strcmp(event, "discarded"))
            fail("unknown-feedback");
        wl_list_remove(&f->link);
        free(f);
        break;
    }
}

static void destroyed(struct wl_listener *listener, void *data) { fail("surface-destroyed"); }
static struct wl_listener destroy = {.notify = destroyed};

static int drive(int fd, uint32_t mask, void *data)
{
    char command;
    if (read(fd, &command, 1) != 1)
        _exit(0);
    if (wl_list_length(&compositor->seat_list) != 1 ||
        wl_list_length(&compositor->output_list) != 1)
        fail("seat-or-output");
    struct weston_seat *seat = wl_container_of(compositor->seat_list.next, seat, link);
    struct weston_keyboard *kbd = weston_seat_get_keyboard(seat);
    if (!kbd || !kbd->focus || !kbd->focus->resource)
        fail("keyboard-focus");
    if (!surface) {
        if (command != 'F')
            fail("missing-focus-check");
        surface = kbd->focus;
        client = wl_resource_get_client(surface->resource);
        if (client != clock_client)
            fail("missing-clock");
        pid_t pid;
        wl_client_get_credentials(client, &pid, NULL, NULL);
        struct weston_output *output = wl_container_of(compositor->output_list.next, output, link);
        struct weston_mode *mode = output->current_mode;
        dprintf(channel, "focus %d %d %d %u\n", pid, mode->width, mode->height, mode->refresh);
        weston_surface_get_content_size(surface, &width, &height);
        if (width <= 0 || height <= 0 || width > 4096 || height > 4096)
            fail("surface-size");
        size = (size_t)width * height * 4;
        if (!(pixels = malloc(size)))
            fail("allocation");
        repaint.notify = painted;
        wl_signal_add(&output->frame_signal, &repaint);
        commit.notify = committed;
        wl_signal_add(&surface->commit_signal, &commit);
        wl_signal_add(&surface->destroy_signal, &destroy);
        return 0;
    }
    if (kbd->focus != surface || requested)
        fail("not-settled");
    if (command == 'C') {
        int i = phase % 2;
        if (templates[i] || !(templates[i] = malloc(size)))
            fail("calibration");
        snapshot(templates[i]);
        if (templates[0] && templates[1]) {
            // Reject identical templates or unrelated changes (e.g. a cursor).
            size_t count = 0;
            for (size_t j = 0; j < size / 4; j++) {
                unsigned a = (templates[0][j] >> 8) & 255;
                unsigned b = (templates[1][j] >> 8) & 255;
                if (a > 220 && b < 35)
                    count++;
            }
            if (count < 1000)
                fail("missing-band");
        }
        dprintf(channel, "calibrated %d\n", i);
        return 0;
    }
    if (command != 'I' || phase >= 9)
        fail("command");
    phase++;
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    weston_keyboard_send_key(kbd, &t, KEY_X, WL_KEYBOARD_KEY_STATE_PRESSED);
    weston_keyboard_send_key(kbd, &t, KEY_X, WL_KEYBOARD_KEY_STATE_RELEASED);
    return 0;
}

int wet_module_init(struct weston_compositor *ec, int *argc, char *argv[])
{
    compositor = ec;
    if (!getenv("PROBE_FD") || !getenv("APPLIED_FD"))
        return -1;
    channel = atoi(getenv("PROBE_FD"));
    applied = atoi(getenv("APPLIED_FD"));
    wl_list_init(&pending);
    // Select the clock before the first client binds or the event loop starts.
    ec->presentation_clock = CLOCK_MONOTONIC;
    struct wl_event_loop *loop = wl_display_get_event_loop(ec->wl_display);
    if (!wl_display_add_protocol_logger(ec->wl_display, protocol, NULL) ||
        !wl_event_loop_add_fd(loop, channel, WL_EVENT_READABLE, drive, NULL))
        fail("module");
    dprintf(channel, "ready\n");
    return 0;
}
