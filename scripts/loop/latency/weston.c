// Weston 15 module. Only opaque IDs, timings and equality results leave Weston.
#include <weston.h>
#include <libweston/libweston.h>
#include <linux/input-event-codes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include "refresh.h"

static int channel, applied;
static struct wl_client *clock_client;
static struct weston_compositor *compositor;
static struct weston_surface *surface;
static struct wl_client *client;
static struct wl_listener commit, repaint, tick;
static const struct nina_refresh *refresh;
static uint64_t target;
static int stall_phase = -1;
static uint32_t requested, sampled_id;
static bool sample_presented;
enum { RESET = 17, EDITS = 300 };
static int phase, remaining;
static uint16_t *cell;
static bool navigation, completion;
static int columns[18];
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
    // The first repaint after this commit: its entry (the frame's latch), and
    // when Weston scheduled it and for which presentation.
    long long latch, scheduled, intended;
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
    // Fixed-width, append-only outcome journal. The driver validates every
    // entry. This upper bound alone never identifies the rendered edit.
    struct stat status;
    if (fstat(applied, &status) || status.st_size < 4 || status.st_size > 4 * (phase + 1))
        fail("outcome-journal");
    f->outcome = status.st_size / 4 - 1;
    wl_list_insert(&pending, &f->link);
}

// Green vs magenta is invariant to channel order, inactive-pane dimming and
// changing luminance. Only interiors that switch strongly in both controls
// can identify edits. Every such pixel must agree, not a majority vote.
static int chroma(uint32_t p)
{
    int green = (p >> 8) & 255;
    int other = ((p & 255) + ((p >> 16) & 255)) / 2;
    return green - other;
}

static bool witness(size_t j)
{
    return chroma(templates[0][j]) > 90 && chroma(templates[1][j]) < -90;
}

static int whole_image(void)
{
    bool first = true, second = true;
    for (size_t j = 0; j < size / 4; j++) {
        if (!witness(j))
            continue;
        int c = chroma(pixels[j]);
        first &= c > 0;
        second &= c < 0;
    }
    return first ? 0 : second ? 1 : -1;
}

// Locate the word's 18 color bands from the same two real control frames.
// Do not assume a particular font, gutter width, or vertical scroll pose.
static void locate_columns(void)
{
    int count = 0, start = -1;
    for (int x = 0; x <= width; x++) {
        int hits = 0;
        if (x < width)
            for (int y = 0; y < height; y++)
                hits += witness((size_t)y * width + x);
        if (hits >= 3) {
            if (start < 0)
                start = x;
        } else if (start >= 0) {
            if (count == 18 || x - start < 3)
                fail("ambiguous-column");
            columns[count++] = (start + x) / 2;
            start = -1;
        }
    }
    if (count != 18)
        fail("missing-columns");
}

// A scroll advances when a complete code enters view, even between settled
// poses. Complementary bands reject incomplete rows.
static int visible_position(void)
{
    int furthest = -1;
    for (int y = 0; y < height; y++) {
        unsigned code = 0;
        int bit = 0;
        for (; bit < 18; bit++) {
            const uint32_t *p = &pixels[(size_t)y * width + columns[bit]];
            if (chroma(p[-1]) < -40 && chroma(p[0]) < -40 && chroma(p[1]) < -40)
                code |= 1u << bit;
            else if (chroma(p[-1]) <= 40 || chroma(p[0]) <= 40 || chroma(p[1]) <= 40)
                break;
        }
        if (bit != 18 || ((code & 511) ^ (code >> 9)) != 511)
            continue;
        int position = code & 511;
        if (position > EDITS)
            fail("unknown-position");
        if (position > furthest)
            furthest = position;
    }
    return furthest;
}

// Only the selected completion row uses cyan ink. Two guard glyphs give
// the actual scale and origin. Each intervening pair contains exactly one
// glyph, on the left for zero and the right for one.
static int selected_item(void)
{
    int selected = -1;
    for (int y = 0; y < height; y++) {
        int bars[11], n = 0;
        bool ink = false;
        for (int x = 0; x < width; x++) {
            uint32_t p = pixels[(size_t)y * width + x];
            int red = p & 255;
            bool cyan = (int)((p >> 16) & 255) - red > 70 && (int)((p >> 8) & 255) - red > 70;
            if (cyan && !ink) {
                if (n == 11) {
                    n++;
                    break;
                }
                bars[n++] = x;
            }
            ink = cyan;
        }
        if (n != 11)
            continue;
        int span = bars[10] - bars[0];
        if (span < 19 * 3)
            continue;
        int index = 0, bit = 0;
        for (; bit < 9; bit++) {
            int pos = 19 * (bars[bit + 1] - bars[0]);
            int slot = (pos + span / 2) / span;
            if (abs(pos - slot * span) * 3 > span || slot < 2 * bit + 1 || slot > 2 * bit + 2)
                break;
            if (slot == 2 * bit + 2)
                index |= 1 << bit;
        }
        if (bit != 9)
            continue;
        if (index > EDITS || (selected != -1 && selected != index))
            fail("ambiguous-menu");
        selected = index;
    }
    return selected;
}

// Each mask turns a different subset of the 300 edits magenta. Assign all
// witness pixels to their edit, without knowing any grid coordinates.
static void label_pixels(void)
{
    if (phase < 8 || phase >= RESET || !templates[0] || !templates[1] || (phase > 8 && !cell))
        fail("mask-order");
    if (phase == 8 && !(cell = calloc(size / 4, sizeof *cell)))
        fail("allocation");
    for (size_t j = 0; j < size / 4; j++) {
        if (!witness(j) || chroma(pixels[j]) > 0)
            continue;
        if (chroma(pixels[j]) == 0)
            fail("unstable-mask");
        cell[j] |= 1u << (phase - 8);
    }
}

// A valid image contains exactly a prefix of changed cells. Ignore unrelated
// animation outside the calibrated regions. Never use latest-input attribution.
static int visible_prefix(void)
{
    int last_dark = 0, first_light = EDITS + 1;
    for (size_t j = 0; j < size / 4; j++) {
        int id = cell[j];
        if (!id)
            continue;
        if (chroma(pixels[j]) > 0) {
            if (id < first_light)
                first_light = id;
        } else if (chroma(pixels[j]) < 0) {
            if (id > last_dark)
                last_dark = id;
        } else {
            return -1;
        }
    }
    return last_dark + 1 == first_light ? last_dark : -1;
}

// commit_signal can still expose the previous GL texture. Sample the newest
// commit after the renderer has painted it, never at feedback delivery (a
// subsequent buffer may already be attached then). Only presented counts.
static void painted(struct wl_listener *listener, void *data)
{
    struct frame *each;
    wl_list_for_each(each, &pending, link)
    {
        if (!each->latch) {
            each->latch = refresh->repaint_ns;
            each->scheduled = refresh->scheduled_ns;
            each->intended = refresh->intended_ns;
        }
    }
    if (wl_list_empty(&pending))
        return;
    struct frame *f = wl_container_of(pending.next, f, link);
    if (f->sampled)
        return;
    f->sampled = true;
    // Negative control inside GL repaint, before the backend can queue this buffer.
    if (f->outcome == stall_phase && stall_phase > 0) {
        struct timespec delay = {.tv_nsec = 65000000};
        if (clock_nanosleep(CLOCK_MONOTONIC, 0, &delay, NULL))
            fail("paint-stall");
        stall_phase = -1;
    }
    snapshot(pixels);
    sampled_id = f->id;
    sample_presented = false;
    if (navigation && phase >= 8) {
        f->pattern = completion && phase >= RESET ? selected_item() : visible_position();
        return;
    }
    if (phase > RESET) {
        f->pattern = visible_prefix();
        return;
    }
    f->pattern = templates[0] && templates[1] ? whole_image() : -1;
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
            dprintf(channel, "input %d %lld %lu %lu %lu %lu\n", phase, now(), target,
                    refresh->output->msc, refresh->idle, refresh->during_paint);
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
            if (sampled_id == f->id)
                sample_presented = true;
            uint64_t sec = ((uint64_t)a[0].u << 32) | a[1].u;
            uint64_t msc = ((uint64_t)a[4].u << 32) | a[5].u;
            if (!msc || msc != refresh->output->msc)
                fail("feedback-msc");
            if (!f->latch || f->latch < f->time)
                fail("unlatched-presentation");
            // Expiration of the presenting refresh, on the kernel timer grid.
            long long grid = refresh->origin_ns +
                             (long long)(msc - refresh->origin_msc - 1) * refresh->interval_ns;
            dprintf(channel, "presented %d %d %lld %llu %u %lu %lu %lld %lld %lld %lld\n",
                    f->outcome, f->pattern, f->time, sec * 1000000000ULL + a[2].u, a[3].u, msc,
                    refresh->during_paint, f->latch, f->scheduled, f->intended, grid);
        } else if (strcmp(event, "discarded"))
            fail("unknown-feedback");
        wl_list_remove(&f->link);
        free(f);
        break;
    }
}

static void destroyed(struct wl_listener *listener, void *data) { fail("surface-destroyed"); }
static struct wl_listener destroy = {.notify = destroyed};

static struct weston_keyboard *keyboard(void)
{
    if (wl_list_length(&compositor->seat_list) != 1)
        fail("seat");
    struct weston_seat *seat = wl_container_of(compositor->seat_list.next, seat, link);
    struct weston_keyboard *kbd = weston_seat_get_keyboard(seat);
    if (!kbd || (surface && kbd->focus != surface))
        fail("keyboard-focus");
    return kbd;
}

static void refreshed(struct wl_listener *listener, void *data)
{
    while (remaining && refresh->output->msc + 1 >= target) {
        struct weston_keyboard *kbd = keyboard();
        struct timespec t;
        if (clock_gettime(CLOCK_MONOTONIC, &t))
            fail("input-clock");
        phase++;
        weston_keyboard_send_key(kbd, &t, KEY_X, WL_KEYBOARD_KEY_STATE_PRESSED);
        weston_keyboard_send_key(kbd, &t, KEY_X, WL_KEYBOARD_KEY_STATE_RELEASED);
        target++;
        remaining--;
    }
}

static int drive(int fd, uint32_t mask, void *data)
{
    char command;
    if (read(fd, &command, 1) != 1)
        _exit(0);
    if (wl_list_length(&compositor->output_list) != 1)
        fail("output");
    struct weston_keyboard *kbd = keyboard();
    if (!surface) {
        if (command != 'F')
            fail("missing-focus-check");
        if (!kbd->focus || !kbd->focus->resource) {
            dprintf(channel, "waiting\n");
            return 0;
        }
        surface = kbd->focus;
        client = wl_resource_get_client(surface->resource);
        if (client != clock_client)
            fail("missing-clock");
        pid_t pid;
        wl_client_get_credentials(client, &pid, NULL, NULL);
        struct weston_output *output = wl_container_of(compositor->output_list.next, output, link);
        if (output != refresh->output || !output->msc)
            fail("refresh-source");
        struct weston_mode *mode = output->current_mode;
        dprintf(channel, "focus %d %d %d %u %ld\n", pid, mode->width, mode->height, mode->refresh,
                refresh->interval_ns);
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
    if (command == 'Q') {
        // Side-effect free: refreshes so far without a repaint.
        dprintf(channel, "idle %lu\n", refresh->idle);
        return 0;
    }
    if (remaining || requested || stall_phase > 0)
        fail("not-settled");
    if ((command == 'C' || command == 'M' || command == 'R') && !sample_presented)
        fail("unpresented-calibration");
    if (command == 'C') {
        int i = phase % 2;
        if (templates[i] || !(templates[i] = malloc(size)))
            fail("calibration");
        memcpy(templates[i], pixels, size);
        if (templates[0] && templates[1]) {
            // Reject identical templates or unrelated changes (e.g. a cursor).
            size_t count = 0;
            for (size_t j = 0; j < size / 4; j++) {
                if (witness(j))
                    count++;
            }
            if (count < 1000)
                fail("missing-band");
            if (navigation)
                locate_columns();
        }
        dprintf(channel, "calibrated %d\n", i);
        return 0;
    }
    if (command == 'M') {
        label_pixels();
        dprintf(channel, "mask %d\n", phase);
        return 0;
    }
    if (command == 'R' && phase == RESET && navigation) {
        if ((completion ? selected_item() : visible_position()) != 0)
            fail("reset-position");
        remaining = EDITS;
    } else if (command == 'R' && phase == RESET && cell) {
        int counts[EDITS + 1] = {0};
        for (size_t j = 0; j < size / 4; j++) {
            if (cell[j] > EDITS || (cell[j] != 0) != witness(j))
                fail("uncalibrated-pixel");
            counts[cell[j]]++;
        }
        for (int id = 1; id <= EDITS; id++)
            if (counts[id] < 8)
                fail("invisible-edit");
        if (visible_prefix() != 0)
            fail("reset-image");
        remaining = EDITS;
    } else if ((command == 'I' || command == 'S') && phase < RESET) {
        remaining = 1;
    } else {
        fail("command");
    }
    if (command == 'S')
        stall_phase = phase + 1;
    // Deliver on the next tick, due at the following one. A late dispatch
    // must not move this deadline forward.
    target = refresh->output->msc + 2;
    return 0;
}

int wet_module_init(struct weston_compositor *ec, int *argc, char *argv[])
{
    compositor = ec;
    if (!getenv("PROBE_FD") || !getenv("APPLIED_FD"))
        return -1;
    const char *nav = getenv("PROBE_NAVIGATION");
    navigation = nav != NULL;
    completion = nav && !strcmp(nav, "completion");
    channel = atoi(getenv("PROBE_FD"));
    applied = atoi(getenv("APPLIED_FD"));
    wl_list_init(&pending);
    refresh = weston_plugin_api_get(ec, NINA_REFRESH_API, sizeof *refresh);
    if (!refresh || ec->presentation_clock != CLOCK_MONOTONIC)
        fail("private-refresh-backend");
    tick.notify = refreshed;
    wl_signal_add(refresh->tick, &tick);
    struct wl_event_loop *loop = wl_display_get_event_loop(ec->wl_display);
    if (!wl_display_add_protocol_logger(ec->wl_display, protocol, NULL) ||
        !wl_event_loop_add_fd(loop, channel, WL_EVENT_READABLE, drive, NULL))
        fail("module");
    dprintf(channel, "ready\n");
    return 0;
}
