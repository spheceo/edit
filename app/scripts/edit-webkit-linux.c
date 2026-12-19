// edit-webkit on Linux: an effect's page drawn by WebKitGTK, for apps/server/src/webkit_page.ts, which speaks to it exactly
// as to the Mac's (scripts/edit-webkit.swift, whose header has the protocol): one JSON command a line on stdin, one
// answer a line on stdout. Render chunks use stream-rgba to write straight-alpha frames to FFmpeg in order.
// Effects were drawn in Chrome here; this draws the same pages 1.05-2.8x faster (Dec 3,
// mandalorian, ten of the team's effects at 1080p, two pages each: 386 s of drawing against Chrome's 843), most of it
// because a frame's snapshot is taken in ~10 ms where Chrome's screenshot took 80-150. Its PNGs are written on threads
// of their own, as the Mac's are.
//
//   edit-webkit <width> <height> [cpu]
//
// `cpu`: drawn without the graphics card (a render whose page has no WebGL, browser/mod.rs), as Chrome's software
// renders were, 1.9x Chrome's speed on a keyline over footage (9.5 frames a second to 5.1, Dec 18) and within 41 dB of
// this helper's frames on the card.
//
// WebKitGTK, not WPE: Ubuntu has shipped no WPE WebKit since 22.04, and WebKitGTK 2.52 (on every Ubuntu desktop, its
// libwebkit2gtk-4.1-0) is the same engine. It needs a display: a desktop's Wayland or X11 (found in XDG_RUNTIME_DIR
// when the server wasn't given one); with none, or without the library, it won't start and renders stay in Chrome.
// GTK's display-less broadway backend draws WebGL wrong (its layer over the whole page), so it isn't used.
//
// What WebKitGTK draws unlike Chrome, set right here so the page and Edit's runtime (and every render's key) stay as
// they are (each checked against Chrome on the team's effects, Dec 3):
// - canvas text on a `middle`, `top`, `hanging`, `bottom` or `ideographic` baseline is placed by the font's bounding
//   box, Chrome's by its em box (8.7 px apart for `middle` in Geist Bold at 100 px): drawn as Chrome does
//   (edit-webkit-linux.js);
// - a canvas's `ctx.filter` is behind a switch (CanvasFilters), and drawn only for a canvas in the document: the page's
//   detached canvases are kept in a hidden holder (edit-webkit-linux.js);
// - the generic families and an unknown face fall back to fontconfig's (Noto) where Chrome's are Times New Roman and
//   Arial: set to Chrome's;
// - a <video> the page doesn't lay out (display:none, or never in the document, as every footage effect's is) loads
//   and seeks but is drawn onto a canvas as nothing: laid out unseen, 2 px and transparent (edit-webkit-linux.js);
// - hidden-page timer throttling is off, as on the Mac.
// A JSC context of this program's own stalls WebKit's answers to script calls, so commands are read by a small JSON
// reader here.

#define _GNU_SOURCE
#include <cairo.h>
#include <errno.h>
#include <fcntl.h>
#include <glib/gstdio.h>
#include <gtk/gtk.h>
#include <png.h>
#include <setjmp.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <webkit2/webkit2.h>

// The page's shim (edit-webkit-linux.js), built in from its file (SHIM_PATH, given by scripts/build-webkit.sh).
__asm__(".section .rodata\n.global edit_webkit_shim\nedit_webkit_shim:\n.incbin \"" SHIM_PATH "\"\n.byte 0\n.previous");
extern const char edit_webkit_shim[];

static WebKitWebView *view;
static GtkWidget *win;
static int width = 1920, height = 1080;
static gint64 loading = 0;
static gboolean load_failed = FALSE;

static void say(const char *line) {
  fputs(line, stdout);
  fputc('\n', stdout);
  fflush(stdout);
}

static void escape(GString *out, const char *s) {
  g_string_append_c(out, '"');
  for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
    if (*p == '"') g_string_append(out, "\\\"");
    else if (*p == '\\') g_string_append(out, "\\\\");
    else if (*p == '\n') g_string_append(out, "\\n");
    else if (*p < 0x20) g_string_append_printf(out, "\\u%04x", *p);
    else g_string_append_c(out, *p);
  }
  g_string_append_c(out, '"');
}

static void say_error(gint64 id, const char *error) {
  GString *out = g_string_new(NULL);
  g_string_append_printf(out, "{\"id\":%" G_GINT64_FORMAT ",\"error\":", id);
  escape(out, error);
  g_string_append_c(out, '}');
  say(out->str);
  g_string_free(out, TRUE);
}

static void say_ok(gint64 id) {
  char line[64];
  snprintf(line, sizeof line, "{\"id\":%" G_GINT64_FORMAT ",\"ok\":true}", id);
  say(line);
}

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1000.0 + t.tv_nsec / 1e6;
}
static double tenth(double ms) { return ms < 0 ? 0 : ((gint64)(ms * 10 + 0.5)) / 10.0; }

static char *json_string(const char **p);

// ---- evaluate

typedef void (*Evaluated)(char *json_value, char *error, gpointer data);
typedef struct { Evaluated done; gpointer data; } EvalCall;

static void evaluated(GObject *source, GAsyncResult *result, gpointer user) {
  EvalCall *call = user;
  GError *error = NULL;
  JSCValue *value = webkit_web_view_call_async_javascript_function_finish(WEBKIT_WEB_VIEW(source), result, &error);
  if (value == NULL) {
    call->done(NULL, g_strdup(error ? error->message : "the page threw"), call->data);
    g_clear_error(&error);
  } else {
    char *text = jsc_value_to_json(value, 0);
    call->done(text != NULL ? text : g_strdup("null"), NULL, call->data);
    g_object_unref(value);
  }
  g_free(call);
}

static void evaluate(const char *expression, Evaluated done, gpointer data) {
  EvalCall *call = g_new0(EvalCall, 1);
  call->done = done;
  call->data = data;
  char *body = g_strdup_printf("return await (\n%s\n)", expression);
  webkit_web_view_call_async_javascript_function(view, body, -1, NULL, NULL, NULL, NULL, evaluated, call);
  g_free(body);
}

static void eval_answered(char *value, char *error, gpointer data) {
  gint64 id = GPOINTER_TO_SIZE(data);
  if (error != NULL) say_error(id, error);
  else {
    GString *out = g_string_new(NULL);
    g_string_append_printf(out, "{\"id\":%" G_GINT64_FORMAT ",\"value\":%s}", id, value);
    say(out->str);
    g_string_free(out, TRUE);
  }
  g_free(value);
  g_free(error);
}

// ---- snapshot

typedef void (*Shot)(cairo_surface_t *surface, const char *error, gpointer data);
typedef struct { Shot done; gpointer data; } ShotCall;

static void snapped(GObject *source, GAsyncResult *result, gpointer user) {
  ShotCall *call = user;
  GError *error = NULL;
  cairo_surface_t *surface = webkit_web_view_get_snapshot_finish(WEBKIT_WEB_VIEW(source), result, &error);
  call->done(surface, surface == NULL ? (error ? error->message : "WebKit drew nothing") : NULL, call->data);
  g_clear_error(&error);
  g_free(call);
}

static void snapshot(Shot done, gpointer data) {
  ShotCall *call = g_new0(ShotCall, 1);
  call->done = done;
  call->data = data;
  webkit_web_view_get_snapshot(view, WEBKIT_SNAPSHOT_REGION_VISIBLE, WEBKIT_SNAPSHOT_OPTIONS_TRANSPARENT_BACKGROUND, NULL, snapped, call);
}

/** `surface`'s `x, y, w, h` at `scale`, or itself when that's what it already is. */
static cairo_surface_t *cropped(cairo_surface_t *surface, double x, double y, double w, double h, double scale) {
  int pw = (int)(w * scale + 0.5), ph = (int)(h * scale + 0.5);
  if (x == 0 && y == 0 && cairo_image_surface_get_width(surface) == pw && cairo_image_surface_get_height(surface) == ph) return cairo_surface_reference(surface);
  cairo_surface_t *out = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, pw, ph);
  cairo_t *cr = cairo_create(out);
  cairo_scale(cr, scale, scale);
  cairo_set_source_surface(cr, surface, -x, -y);
  cairo_pattern_set_filter(cairo_get_source(cr), CAIRO_FILTER_GOOD);
  cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
  cairo_paint(cr);
  cairo_destroy(cr);
  return out;
}

static cairo_status_t into_string(void *closure, const unsigned char *data, unsigned int length) {
  g_byte_array_append(closure, data, length);
  return CAIRO_STATUS_SUCCESS;
}

typedef struct { gint64 id; double x, y, w, h, scale; } ShotAsk;

static void shot_answered(cairo_surface_t *surface, const char *error, gpointer data) {
  ShotAsk *ask = data;
  if (surface == NULL) say_error(ask->id, error);
  else {
    cairo_surface_t *part = cropped(surface, ask->x, ask->y, ask->w, ask->h, ask->scale);
    GByteArray *png = g_byte_array_new();
    cairo_surface_write_to_png_stream(part, into_string, png);
    char *base = g_base64_encode(png->data, png->len);
    GString *out = g_string_new(NULL);
    g_string_append_printf(out, "{\"id\":%" G_GINT64_FORMAT ",\"data\":\"%s\"}", ask->id, base);
    say(out->str);
    g_string_free(out, TRUE);
    g_free(base);
    g_byte_array_unref(png);
    cairo_surface_destroy(part);
    cairo_surface_destroy(surface);
  }
  g_free(ask);
}

/** Fast scan: whether any pixel in `surface` (ARGB32) has alpha < 255. */
static gboolean surface_has_alpha(cairo_surface_t *surface) {
  cairo_surface_flush(surface);
  if (cairo_image_surface_get_format(surface) != CAIRO_FORMAT_ARGB32) return FALSE;
  int w = cairo_image_surface_get_width(surface), h = cairo_image_surface_get_height(surface);
  int stride = cairo_image_surface_get_stride(surface);
  const unsigned char *data = cairo_image_surface_get_data(surface);
  for (int y = 0; y < h; y++) {
    const guint32 *row = (const guint32 *)(data + (gsize)y * stride);
    for (int x = 0; x < w; x++) {
      if ((row[x] >> 24) != 0xff) return TRUE;
    }
  }
  return FALSE;
}

static void alpha_answered(cairo_surface_t *surface, const char *error, gpointer data) {
  gint64 id = GPOINTER_TO_SIZE(data);
  if (surface == NULL) {
    say_error(id, error);
    return;
  }
  cairo_surface_t *part = cropped(surface, 0, 0, width, height, 1);
  gboolean alpha = surface_has_alpha(part);
  cairo_surface_destroy(part);
  cairo_surface_destroy(surface);
  char line[96];
  snprintf(line, sizeof line, "{\"id\":%" G_GINT64_FORMAT ",\"alpha\":%s}", id, alpha ? "true" : "false");
  say(line);
}

// ---- frames

/** Frames being written at once, at most: each holds its picture (8 MB at 1080p) until written. */
#define WRITING_MOST 4

typedef struct {
  gint64 id;
  GArray *indexes;
  double fps;
  char *dir;
  char *fifo;         // Non-NULL for streaming raw pixels to FFmpeg.
  gboolean straight;  // Straight RGBA, matching the pixels previously stored in PNGs.
  gboolean stop_on_alpha, restack;
  GAsyncQueue *queue; // Ordered queue for the single raw-FIFO writer thread
  GThread *writer;    // Dedicated ordered writer thread for raw frames
  int seek_ms;
  guint at;
  int writing;
  gboolean drawing, ended;
  int refs;
  // The frame being drawn.
  int index;
  double time, began, sought;
  guint late;
  gboolean answered;
} Frames;

typedef struct {
  Frames *frames;
  cairo_surface_t *surface;
  int index;
  char *path;
  double began, sought, shot, done;
  gint64 bytes;
  gboolean alpha;
  char *error;
} Write;

static void frames_unref(Frames *f) {
  if (--f->refs > 0) return;
  if (f->writer) g_thread_join(f->writer);
  if (f->queue) g_async_queue_unref(f->queue);
  g_array_unref(f->indexes);
  g_free(f->dir);
  g_free(f->fifo);
  g_free(f);
}

static void frames_fail(Frames *f, const char *error) {
  if (f->ended) return;
  f->ended = TRUE;
  if (f->queue) g_async_queue_push(f->queue, GINT_TO_POINTER(1)); // sentinel to close FIFO
  say_error(f->id, error);
}

static void frames_next(Frames *f);

static gboolean written(gpointer data) {
  Write *w = data;
  Frames *f = w->frames;
  f->writing--;
  if (w->error != NULL) frames_fail(f, w->error);
  else if (!f->ended) {
    char line[280];
    snprintf(line, sizeof line, "{\"id\":%" G_GINT64_FORMAT ",\"frame\":%d,\"bytes\":%" G_GINT64_FORMAT ",\"alpha\":%s,\"seek_ms\":%.1f,\"shot_ms\":%.1f,\"write_ms\":%.1f}", f->id, w->index, w->bytes,
             w->alpha ? "true" : "false", tenth(w->sought - w->began), tenth(w->shot - w->sought), tenth(w->done - w->shot));
    say(line);
  }
  frames_next(f);
  frames_unref(f);
  g_free(w->error);
  g_free(w->path);
  g_free(w);
  return G_SOURCE_REMOVE;
}

static gboolean write_all(int fd, const unsigned char *buf, size_t len, char **error) {
  size_t off = 0;
  while (off < len) {
    ssize_t n = write(fd, buf + off, len - off);
    if (n < 0) {
      if (errno == EINTR) continue;
      *error = g_strdup(g_strerror(errno));
      return FALSE;
    }
    off += (size_t)n;
  }
  return TRUE;
}

/** Convert one Cairo row to straight RGBA, as both the PNG and raw inputs expect it. */
static void rgba_row(unsigned char *out, const guint32 *in, int width, gboolean opaque) {
  for (int x = 0; x < width; x++, out += 4) {
    guint32 p = in[x];
    unsigned a = opaque ? 255 : p >> 24, r = (p >> 16) & 0xff, g = (p >> 8) & 0xff, b = p & 0xff;
    if (a != 0 && a != 255) {
      r = (r * 255 + a / 2) / a;
      g = (g * 255 + a / 2) / a;
      b = (b * 255 + a / 2) / a;
    }
    out[0] = r;
    out[1] = g;
    out[2] = b;
    out[3] = a;
  }
}

/** Dedicated ordered writer for raw frames to `f->fifo`. */
static gpointer stream_writer(gpointer data) {
  Frames *f = data;
  int fd = -1;
  char *open_err = NULL;
  unsigned char *rgba = NULL;
  size_t rgba_size = 0;
  for (;;) {
    gpointer item = g_async_queue_pop(f->queue);
    if (item == GINT_TO_POINTER(1)) break;
    Write *w = item;
    if (fd < 0 && open_err == NULL) {
      do {
        // For stream-rgba the server has already opened the read end. If its encoder has quit, fail instead of
        // blocking here. The original stream operation opens concurrently with its reader.
        fd = open(f->fifo, O_WRONLY | (f->straight ? O_NONBLOCK : 0));
      } while (fd < 0 && errno == EINTR);
      if (fd >= 0 && f->straight && fcntl(fd, F_SETFL, 0) < 0) {
        open_err = g_strdup(g_strerror(errno));
        close(fd);
        fd = -1;
      }
      if (fd < 0 && open_err == NULL) open_err = g_strdup(g_strerror(errno));
#ifdef F_SETPIPE_SZ
      if (fd >= 0) (void)fcntl(fd, F_SETPIPE_SZ, 1024 * 1024);
#endif
    }
    if (open_err != NULL) {
      w->error = g_strdup_printf("raw pipe open failed: %s", open_err);
      cairo_surface_destroy(w->surface);
    } else {
      cairo_surface_flush(w->surface);
      int sw = cairo_image_surface_get_width(w->surface);
      int sh = cairo_image_surface_get_height(w->surface);
      int stride = cairo_image_surface_get_stride(w->surface);
      const unsigned char *pixels = cairo_image_surface_get_data(w->surface);
      if (!f->stop_on_alpha) w->alpha = surface_has_alpha(w->surface);
      char *why = NULL;
      gboolean ok = TRUE;
      if (f->straight) {
        size_t row = (size_t)sw * 4, size = row * (size_t)sh;
        if (rgba_size < size) {
          rgba = g_realloc(rgba, size);
          rgba_size = size;
        }
        gboolean opaque = cairo_image_surface_get_format(w->surface) != CAIRO_FORMAT_ARGB32;
        for (int y = 0; y < sh; y++) {
          rgba_row(rgba + (size_t)y * row, (const guint32 *)(pixels + (gsize)y * stride), sw, opaque);
        }
        ok = write_all(fd, rgba, size, &why);
      } else if (stride == sw * 4) {
        ok = write_all(fd, pixels, (size_t)sw * (size_t)sh * 4, &why);
      } else {
        for (int y = 0; y < sh && ok; y++) {
          ok = write_all(fd, pixels + (gsize)y * stride, (size_t)sw * 4, &why);
        }
      }
      cairo_surface_destroy(w->surface);
      if (!ok) {
        w->error = g_strdup_printf("frame %d raw write failed: %s", w->index, why ? why : "unknown");
        g_free(why);
        if (fd >= 0) close(fd), fd = -1;
        open_err = g_strdup("pipe closed");
      } else {
        w->bytes = (gint64)sw * (gint64)sh * 4;
      }
    }
    w->done = now_ms();
    g_idle_add(written, w);
  }
  if (fd >= 0) close(fd);
  g_free(rgba);
  g_free(open_err);
  return NULL;
}

/**
 * `surface` (cairo's premultiplied ARGB) as a straight-alpha RGBA PNG at `path`, fast: zlib's quickest level with the
 * Up filter. cairo's own writer took ~340 ms a 1080p frame (zlib's default level), which held a page to 5 frames a
 * second; this takes a tenth of that for a file about a third larger, which lives only until its chunk is encoded.
 */
static gboolean write_png(cairo_surface_t *surface, const char *path, char **error) {
  cairo_surface_flush(surface);
  int w = cairo_image_surface_get_width(surface), h = cairo_image_surface_get_height(surface);
  int stride = cairo_image_surface_get_stride(surface);
  const unsigned char *data = cairo_image_surface_get_data(surface);
  gboolean opaque = cairo_image_surface_get_format(surface) != CAIRO_FORMAT_ARGB32;
  errno = 0;
  FILE *out = fopen(path, "wb");
  if (out == NULL) {
    *error = g_strdup(g_strerror(errno));
    return FALSE;
  }
  png_structp png = png_create_write_struct(PNG_LIBPNG_VER_STRING, NULL, NULL, NULL);
  png_infop info = png ? png_create_info_struct(png) : NULL;
  unsigned char *row = g_malloc((gsize)w * 4);
  if (png == NULL || info == NULL || setjmp(png_jmpbuf(png))) {
    png_destroy_write_struct(&png, &info);
    fclose(out);
    g_free(row);
    *error = g_strdup(errno != 0 ? g_strerror(errno) : "libpng failed");
    return FALSE;
  }
  png_init_io(png, out);
  png_set_compression_level(png, 1);
  png_set_filter(png, 0, PNG_FILTER_UP);
  png_set_IHDR(png, info, w, h, 8, PNG_COLOR_TYPE_RGB_ALPHA, PNG_INTERLACE_NONE, PNG_COMPRESSION_TYPE_DEFAULT, PNG_FILTER_TYPE_DEFAULT);
  png_write_info(png, info);
  for (int y = 0; y < h; y++) {
    rgba_row(row, (const guint32 *)(data + (gsize)y * stride), w, opaque);
    png_write_row(png, row);
  }
  png_write_end(png, NULL);
  png_destroy_write_struct(&png, &info);
  g_free(row);
  if (fclose(out) != 0) {
    *error = g_strdup(g_strerror(errno));
    return FALSE;
  }
  return TRUE;
}

static gpointer write_frame(gpointer data) {
  Write *w = data;
  char *partial = g_strconcat(w->path, ".partial", NULL);
  char *why = NULL;
  w->alpha = surface_has_alpha(w->surface);
  gboolean ok = write_png(w->surface, partial, &why);
  cairo_surface_destroy(w->surface);
  if (ok && rename(partial, w->path) != 0) why = g_strdup(g_strerror(errno)), ok = FALSE;
  if (!ok) {
    w->error = g_strdup_printf("frame %d couldn't be written: %s", w->index, why);
    g_free(why);
  } else {
    GStatBuf st;
    w->bytes = g_stat(w->path, &st) == 0 ? st.st_size : 0;
  }
  g_free(partial);
  w->done = now_ms();
  g_idle_add(written, w);
  return NULL;
}

static void frame_shot(cairo_surface_t *surface, const char *error, gpointer data) {
  Frames *f = data;
  f->drawing = FALSE;
  if (surface == NULL) {
    char *said = g_strdup_printf("%s at %.2f s", error, f->time);
    frames_fail(f, said);
    g_free(said);
    frames_unref(f);
    return;
  }
  if (f->ended) {
    cairo_surface_destroy(surface);
    frames_unref(f);
    return;
  }
  Write *w = g_new0(Write, 1);
  w->frames = f;
  w->surface = cropped(surface, 0, 0, width, height, 1);
  cairo_surface_destroy(surface);
  if (f->stop_on_alpha && surface_has_alpha(w->surface)) {
    // The plain pass cannot use this frame. Let its earlier writes finish before starting the stacked pass.
    f->restack = TRUE;
    cairo_surface_destroy(w->surface);
    g_free(w);
    frames_next(f);
    frames_unref(f);
    return;
  }
  w->index = f->index;
  w->began = f->began;
  w->sought = f->sought;
  w->shot = now_ms();
  f->at++;
  f->writing++;
  f->refs++;
  if (f->fifo != NULL) {
    g_async_queue_push(f->queue, w);
  } else {
    w->path = g_strdup_printf("%s/frame-%05d.png", f->dir, f->index);
    g_thread_unref(g_thread_new("edit-webkit-write", write_frame, w));
  }
  frames_next(f);
  frames_unref(f);
}

static void late_errors(char *value, char *error, gpointer data) {
  Frames *f = data;
  char *said;
  const char *at = value;
  char *words = value != NULL && value[0] == '"' ? json_string(&at) : NULL;
  if (words != NULL && words[0] != 0)
    said = g_strdup_printf("its page's seek(%.2f) never finished in %d s, after it said: %s", f->time, f->seek_ms / 1000, words);
  else
    said = g_strdup_printf("its page's seek(%.2f) never finished in %d s", f->time, f->seek_ms / 1000);
  frames_fail(f, said);
  g_free(words);
  g_free(said);
  g_free(value);
  g_free(error);
  frames_unref(f);
}

static gboolean seek_late(gpointer data) {
  Frames *f = data;
  f->late = 0;
  if (!f->answered) {
    f->answered = TRUE;
    f->refs++;
    evaluate("[...window.__edit.errors].join('; ')", late_errors, f);
  }
  return G_SOURCE_REMOVE;
}

static void frame_sought(char *value, char *error, gpointer data) {
  Frames *f = data;
  if (f->answered) {
    g_free(value);
    g_free(error);
    frames_unref(f);
    return;
  }
  f->answered = TRUE;
  if (f->late) g_source_remove(f->late), f->late = 0;
  f->sought = now_ms();
  char *thrown = NULL;
  if (error != NULL) thrown = g_strdup(error);
  else if (value != NULL && value[0] == '"') {
    const char *at = value;
    thrown = json_string(&at);
  }
  g_free(value);
  g_free(error);
  if (thrown != NULL) {
    char *said = g_strdup_printf("its page threw at %.2f s: %s", f->time, thrown);
    frames_fail(f, said);
    g_free(said);
    g_free(thrown);
    f->drawing = FALSE;
    frames_unref(f);
    return;
  }
  snapshot(frame_shot, f);
}

static void frames_next(Frames *f) {
  if (f->ended || f->drawing) return;
  if (f->restack || f->at >= f->indexes->len) {
    if (f->writing == 0) {
      f->ended = TRUE;
      if (f->queue) g_async_queue_push(f->queue, GINT_TO_POINTER(1));
      if (f->writer) {
        g_thread_join(f->writer);
        f->writer = NULL;
      }
      if (f->restack) {
        char line[96];
        snprintf(line, sizeof line, "{\"id\":%" G_GINT64_FORMAT ",\"restack\":true}", f->id);
        say(line);
      } else {
        say_ok(f->id);
      }
    }
    return;
  }
  if (f->writing >= WRITING_MOST) return;
  f->index = g_array_index(f->indexes, int, f->at);
  f->time = f->index / f->fps;
  f->drawing = TRUE;
  f->answered = FALSE;
  f->began = now_ms();
  f->refs++;
  f->late = g_timeout_add(f->seek_ms, seek_late, f);
  char expression[96];
  g_ascii_formatd(expression, sizeof expression, "%.17g", f->time);
  // What the seek says of an error, as the render reads it (effects.ts `seekIn`): its words, else null.
  char *call = g_strdup_printf("(async () => { const said = await window.__edit.seek(%s); return said != null && typeof said.error === \"string\" ? said.error : null; })()", expression);
  evaluate(call, frame_sought, f);
  g_free(call);
}

// ---- commands: one flat JSON object a line, read here (a JSC context of the program's own stalls WebKit's answers)

typedef struct {
  GHashTable *numbers;  // name → double*
  GHashTable *texts;    // name → char*
  GArray *indexes;      // the one list a command has
} Command;

static void command_free(Command *c) {
  g_hash_table_unref(c->numbers);
  g_hash_table_unref(c->texts);
  if (c->indexes) g_array_unref(c->indexes);
  g_free(c);
}

static void space(const char **p) {
  while (**p == ' ' || **p == '\t' || **p == '\r' || **p == '\n') (*p)++;
}

/** The JSON string at `*p`, past it, or NULL. */
static char *json_string(const char **p) {
  if (**p != '"') return NULL;
  (*p)++;
  GString *out = g_string_new(NULL);
  while (**p && **p != '"') {
    if (**p != '\\') {
      g_string_append_c(out, *(*p)++);
      continue;
    }
    (*p)++;
    char e = **p;
    if (e == 0) break;
    (*p)++;
    switch (e) {
      case 'n': g_string_append_c(out, '\n'); break;
      case 't': g_string_append_c(out, '\t'); break;
      case 'r': g_string_append_c(out, '\r'); break;
      case 'b': g_string_append_c(out, '\b'); break;
      case 'f': g_string_append_c(out, '\f'); break;
      case 'u': {
        char hex[5] = {0};
        for (int i = 0; i < 4 && **p; i++) hex[i] = *(*p)++;
        gunichar c = (gunichar)strtoul(hex, NULL, 16);
        if (c >= 0xD800 && c < 0xDC00 && (*p)[0] == '\\' && (*p)[1] == 'u') {
          char low[5] = {0};
          for (int i = 0; i < 4 && (*p)[2 + i]; i++) low[i] = (*p)[2 + i];
          gunichar l = (gunichar)strtoul(low, NULL, 16);
          if (l >= 0xDC00 && l < 0xE000) {
            c = 0x10000 + ((c - 0xD800) << 10) + (l - 0xDC00);
            *p += 6;
          }
        }
        g_string_append_unichar(out, c);
        break;
      }
      default: g_string_append_c(out, e);
    }
  }
  if (**p != '"') {
    g_string_free(out, TRUE);
    return NULL;
  }
  (*p)++;
  return g_string_free(out, FALSE);
}

/** Past one value of any kind (one no command has a use for). */
static gboolean skip(const char **p) {
  space(p);
  if (**p == '"') {
    char *s = json_string(p);
    g_free(s);
    return s != NULL;
  }
  if (**p == '{' || **p == '[') {
    char close = **p == '{' ? '}' : ']';
    (*p)++;
    for (;;) {
      space(p);
      if (**p == close) {
        (*p)++;
        return TRUE;
      }
      if (!skip(p)) return FALSE;
      space(p);
      if (**p == ':' || **p == ',') (*p)++;
      else if (**p != close) return FALSE;
    }
  }
  const char *from = *p;
  while (**p && !strchr(",}] \t\r\n", **p)) (*p)++;
  return *p > from;
}

/** A command's line: its numbers, its strings and its `indexes`; NULL when it isn't one JSON object. */
static Command *parse(const char *line) {
  Command *c = g_new0(Command, 1);
  c->numbers = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
  c->texts = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, g_free);
  const char *p = line;
  space(&p);
  if (*p++ != '{') goto bad;
  for (;;) {
    space(&p);
    if (*p == '}') return c;
    char *name = json_string(&p);
    if (name == NULL) goto bad;
    space(&p);
    if (*p++ != ':') {
      g_free(name);
      goto bad;
    }
    space(&p);
    if (*p == '"') {
      char *value = json_string(&p);
      if (value == NULL) {
        g_free(name);
        goto bad;
      }
      g_hash_table_replace(c->texts, name, value);
    } else if (*p == '[' && strcmp(name, "indexes") == 0) {
      p++;
      g_free(name);
      if (c->indexes) g_array_unref(c->indexes);
      c->indexes = g_array_new(FALSE, FALSE, sizeof(int));
      for (;;) {
        space(&p);
        if (*p == ']') {
          p++;
          break;
        }
        char *end;
        double n = g_ascii_strtod(p, &end);
        if (end == p) goto bad;
        int index = (int)n;
        g_array_append_val(c->indexes, index);
        p = end;
        space(&p);
        if (*p == ',') p++;
      }
    } else if (*p == '-' || (*p >= '0' && *p <= '9')) {
      char *end;
      double *n = g_new(double, 1);
      *n = g_ascii_strtod(p, &end);
      p = end;
      g_hash_table_replace(c->numbers, name, n);
    } else {
      g_free(name);
      if (!skip(&p)) goto bad;
    }
    space(&p);
    if (*p == ',') p++;
    else if (*p != '}') goto bad;
  }
bad:
  command_free(c);
  return NULL;
}

static double number(Command *c, const char *name, double fallback) {
  double *n = g_hash_table_lookup(c->numbers, name);
  return n ? *n : fallback;
}

static const char *text(Command *c, const char *name) { return g_hash_table_lookup(c->texts, name); }

static void resize(int w, int h) {
  width = w;
  height = h;
  gtk_widget_set_size_request(GTK_WIDGET(view), w, h);
  gtk_window_resize(GTK_WINDOW(win), w, h);
}

static void handle(const char *line) {
  Command *command = parse(line);
  if (command == NULL || g_hash_table_lookup(command->numbers, "id") == NULL) {
    char *cut = g_strndup(line, 200), *said = g_strconcat("not a command: ", cut, NULL);
    GString *out = g_string_new("{\"error\":");
    escape(out, said);
    g_string_append_c(out, '}');
    say(out->str);
    g_string_free(out, TRUE);
    g_free(said);
    g_free(cut);
    if (command) command_free(command);
    return;
  }
  gint64 id = (gint64)number(command, "id", 0);
  const char *op = text(command, "op") ? text(command, "op") : "";
  if (strcmp(op, "load") == 0) {
    const char *url = text(command, "url");
    if (url == NULL) say_error(id, "no url");
    else {
      if (loading != 0) say_error(loading, "another page was loaded before this one finished");
      loading = id;
      load_failed = FALSE;
      webkit_web_view_load_uri(view, url);
    }
  } else if (strcmp(op, "resize") == 0) {
    resize((int)number(command, "width", width), (int)number(command, "height", height));
    say_ok(id);
  } else if (strcmp(op, "eval") == 0) {
    const char *expression = text(command, "expression");
    evaluate(expression ? expression : "undefined", eval_answered, GSIZE_TO_POINTER(id));
  } else if (strcmp(op, "shot") == 0) {
    ShotAsk *ask = g_new0(ShotAsk, 1);
    ask->id = id;
    ask->x = number(command, "x", 0);
    ask->y = number(command, "y", 0);
    ask->w = number(command, "width", width);
    ask->h = number(command, "height", height);
    ask->scale = number(command, "scale", 1);
    snapshot(shot_answered, ask);
  } else if (strcmp(op, "alpha") == 0) {
    snapshot(alpha_answered, GSIZE_TO_POINTER(id));
  } else if (strcmp(op, "frames") == 0 || strcmp(op, "stream") == 0 || strcmp(op, "stream-rgba") == 0) {
    Frames *f = g_new0(Frames, 1);
    f->refs = 1;
    f->id = id;
    f->fps = number(command, "fps", 30);
    f->dir = g_strdup(text(command, "dir") ? text(command, "dir") : ".");
    f->indexes = command->indexes ? g_array_ref(command->indexes) : g_array_new(FALSE, FALSE, sizeof(int));
    f->straight = strcmp(op, "stream-rgba") == 0;
    f->stop_on_alpha = f->straight && number(command, "stopOnAlpha", 0) != 0;
    if (f->straight || strcmp(op, "stream") == 0) {
      const char *fifo = text(command, "fifo");
      if (fifo == NULL || fifo[0] == 0) {
        say_error(id, "stream requires fifo");
        frames_unref(f);
        command_free(command);
        return;
      }
      f->fifo = g_strdup(fifo);
      f->queue = g_async_queue_new();
      f->writer = g_thread_new("edit-webkit-stream", stream_writer, f);
    }
    f->seek_ms = (int)number(command, "seekMs", 60000);
    frames_next(f);
    frames_unref(f);
  } else {
    char *said = g_strdup_printf("unknown op %s", op);
    say_error(id, said);
    g_free(said);
  }
  command_free(command);
}

static GString *pending;
/** Commands come in once the first blank page is up: WebKitGTK answers nothing asked of a view before its first load. */
static gboolean started = FALSE;

static void handle_pending(void) {
  for (;;) {
    char *end = memchr(pending->str, '\n', pending->len);
    if (end == NULL) break;
    *end = 0;
    if (end != pending->str) handle(pending->str);
    g_string_erase(pending, 0, end - pending->str + 1);
  }
}

static gboolean readable(GIOChannel *channel, GIOCondition condition, gpointer data) {
  char buffer[65536];
  ssize_t got = read(0, buffer, sizeof buffer);
  if (got < 0 && errno == EINTR) return G_SOURCE_CONTINUE;
  if (got <= 0) exit(0);
  g_string_append_len(pending, buffer, got);
  if (started) handle_pending();
  return G_SOURCE_CONTINUE;
}

// ---- the page

static void load_changed(WebKitWebView *v, WebKitLoadEvent event, gpointer data) {
  if (event != WEBKIT_LOAD_FINISHED) return;
  if (!started) {
    started = TRUE;
    handle_pending();
    return;
  }
  if (load_failed) {
    load_failed = FALSE;
    return;
  }
  say("{\"event\":\"load\"}");
  if (loading != 0) {
    gint64 id = loading;
    loading = 0;
    say_ok(id);
  }
}

static gboolean load_failed_cb(WebKitWebView *v, WebKitLoadEvent event, char *uri, GError *error, gpointer data) {
  load_failed = TRUE;
  if (!started) {
    started = TRUE;
    handle_pending();
    return TRUE;
  }
  if (loading != 0) {
    gint64 id = loading;
    loading = 0;
    say_error(id, error->message);
  }
  return TRUE;
}

static void terminated(WebKitWebView *v, WebKitWebProcessTerminationReason reason, gpointer data) {
  say("{\"event\":\"crashed\"}");
  if (loading != 0) {
    gint64 id = loading;
    loading = 0;
    say_error(id, "WebKit's page process ended");
  }
}

/** The window the page lives in: never on screen, as a GtkOffscreenWindow (whose realize, show, hide and sizing these
 * are), but not one by type. WebKit counts a view "in a window" only under a toplevel that isn't a GtkOffscreenWindow,
 * and until a page is in a window none of its <video> or <audio> starts loading: networkState stays NO_SOURCE with no
 * event at all, so every effect with footage in it waited out its page's `ready` here and was drawn in Chrome
 * (Dec 18, mandalorian). */
typedef struct { GtkWindow parent; } EditHidden;
typedef struct { GtkWindowClass parent_class; } EditHiddenClass;
G_DEFINE_TYPE(EditHidden, edit_hidden, GTK_TYPE_WINDOW)

static void edit_hidden_realize(GtkWidget *widget) {
  GtkAllocation at;
  gtk_widget_set_realized(widget, TRUE);
  gtk_widget_get_allocation(widget, &at);
  GdkWindowAttr attributes = {0};
  attributes.x = at.x;
  attributes.y = at.y;
  attributes.width = at.width;
  attributes.height = at.height;
  attributes.window_type = GDK_WINDOW_OFFSCREEN;
  attributes.event_mask = gtk_widget_get_events(widget) | GDK_EXPOSURE_MASK;
  attributes.visual = gtk_widget_get_visual(widget);
  attributes.wclass = GDK_INPUT_OUTPUT;
  GdkWindow *window = gdk_window_new(gtk_widget_get_parent_window(widget), &attributes, GDK_WA_X | GDK_WA_Y | GDK_WA_VISUAL);
  gtk_widget_set_window(widget, window);
  gtk_widget_register_window(widget, window);
  GtkWidget *child = gtk_bin_get_child(GTK_BIN(widget));
  if (child) gtk_widget_set_parent_window(child, window);
}

static void edit_hidden_size(GtkWidget *widget, gboolean wide, gint *minimum, gint *natural) {
  gint w = 0, h = 0;
  *minimum = *natural = 0;
  GtkWidget *child = gtk_bin_get_child(GTK_BIN(widget));
  if (child && gtk_widget_get_visible(child)) {
    if (wide) gtk_widget_get_preferred_width(child, minimum, natural);
    else gtk_widget_get_preferred_height(child, minimum, natural);
  }
  gtk_window_get_default_size(GTK_WINDOW(widget), &w, &h);
  *minimum = MAX(*minimum, wide ? w : h);
  *natural = MAX(*natural, wide ? w : h);
}
static void edit_hidden_width(GtkWidget *widget, gint *minimum, gint *natural) { edit_hidden_size(widget, TRUE, minimum, natural); }
static void edit_hidden_height(GtkWidget *widget, gint *minimum, gint *natural) { edit_hidden_size(widget, FALSE, minimum, natural); }

static void edit_hidden_allocate(GtkWidget *widget, GtkAllocation *allocation) {
  gtk_widget_set_allocation(widget, allocation);
  if (gtk_widget_get_realized(widget))
    gdk_window_move_resize(gtk_widget_get_window(widget), allocation->x, allocation->y, allocation->width, allocation->height);
  GtkWidget *child = gtk_bin_get_child(GTK_BIN(widget));
  if (child && gtk_widget_get_visible(child)) {
    GtkAllocation inner = {0, 0, allocation->width, allocation->height};
    gtk_widget_size_allocate(child, &inner);
  }
  gtk_widget_queue_draw(widget);
}

static void edit_hidden_fit(GtkWidget *widget) {
  GtkAllocation allocation = {0, 0, 0, 0};
  GtkRequisition wanted;
  gtk_widget_get_preferred_size(widget, &wanted, NULL);
  allocation.width = wanted.width;
  allocation.height = wanted.height;
  gtk_widget_size_allocate(widget, &allocation);
}

static void edit_hidden_show(GtkWidget *widget) {
  // GtkWidget's own show marks it visible; GtkWindow's would put a real window on the desktop.
  GTK_WIDGET_CLASS(g_type_class_peek(GTK_TYPE_WIDGET))->show(widget);
  edit_hidden_fit(widget);
  gtk_widget_map(widget);
}

static void edit_hidden_hide(GtkWidget *widget) { GTK_WIDGET_CLASS(g_type_class_peek(GTK_TYPE_WIDGET))->hide(widget); }

static void edit_hidden_check_resize(GtkContainer *container) {
  if (gtk_widget_get_visible(GTK_WIDGET(container))) edit_hidden_fit(GTK_WIDGET(container));
}

static void edit_hidden_class_init(EditHiddenClass *klass) {
  GtkWidgetClass *widget = GTK_WIDGET_CLASS(klass);
  widget->realize = edit_hidden_realize;
  widget->show = edit_hidden_show;
  widget->hide = edit_hidden_hide;
  widget->size_allocate = edit_hidden_allocate;
  widget->get_preferred_width = edit_hidden_width;
  widget->get_preferred_height = edit_hidden_height;
  GTK_CONTAINER_CLASS(klass)->check_resize = edit_hidden_check_resize;
}
static void edit_hidden_init(EditHidden *self) { (void)self; }

/** A display to draw on: the one given, else the desktop's Wayland (a server started outside the session isn't given it). */
static void find_display(void) {
  if (g_getenv("WAYLAND_DISPLAY") != NULL || g_getenv("DISPLAY") != NULL) return;
  const char *runtime = g_getenv("XDG_RUNTIME_DIR");
  char fallback_runtime[64];
  if (runtime == NULL) {
    snprintf(fallback_runtime, sizeof fallback_runtime, "/run/user/%u", (unsigned)getuid());
    runtime = fallback_runtime;
    g_setenv("XDG_RUNTIME_DIR", runtime, FALSE);
  }
  const char *candidates[] = {"wayland-0", "wayland-1", "wayland-2", NULL};
  for (int i = 0; candidates[i] != NULL; i++) {
    char *path = g_build_filename(runtime, candidates[i], NULL);
    gboolean exists = g_file_test(path, G_FILE_TEST_EXISTS);
    g_free(path);
    if (exists) {
      g_setenv("WAYLAND_DISPLAY", candidates[i], TRUE);
      return;
    }
  }
  if (g_file_test("/tmp/.X11-unix/X0", G_FILE_TEST_EXISTS)) g_setenv("DISPLAY", ":0", TRUE);
}

int main(int argc, char **argv) {
  signal(SIGPIPE, SIG_IGN);
  if (argc > 1 && atoi(argv[1]) > 0) width = atoi(argv[1]);
  if (argc > 2 && atoi(argv[2]) > 0) height = atoi(argv[2]);
  gboolean cpu = argc > 3 && strcmp(argv[3], "cpu") == 0;
  find_display();
  // The page's frames come over in shared memory, not as GPU buffers: an offscreen window has no
  // OpenGL, and WebKit drawing a GPU buffer into it asks GDK for a GL context, which aborts the
  // helper ("GDK is not able to create a GL context", every render on mandalorian's NVIDIA
  // Hyprland desktop, Dec 3). The page itself still draws on the GPU.
  g_setenv("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1", FALSE);
  // Without the card, this process too opens none (GTK would make a GL context on it all the same).
  if (cpu) g_setenv("GDK_GL", "disable", TRUE);
  // Footage is decoded on the CPU (FFmpeg's decoders, gst-libav): GStreamer would pick the NVIDIA card's first
  // (nvh264dec ranks above avdec_h264), a CUDA decoder per page beside the page's own drawing on the card that hung
  // under four Chromes. With none on the CPU a video can't play, and the render is drawn in Chrome (browser/mod.rs).
  g_setenv("GST_PLUGIN_FEATURE_RANK",
           "nvh264dec:NONE,nvh265dec:NONE,nvvp8dec:NONE,nvvp9dec:NONE,nvav1dec:NONE,nvmpegvideodec:NONE,"
           "nvmpeg2videodec:NONE,nvmpeg4videodec:NONE,nvjpegdec:NONE,nvh264sldec:NONE,nvh265sldec:NONE,"
           "nvvp8sldec:NONE,nvvp9sldec:NONE,nvav1sldec:NONE,vah264dec:NONE,vah265dec:NONE,vavp8dec:NONE,"
           "vavp9dec:NONE,vaav1dec:NONE,vampeg2dec:NONE,vajpegdec:NONE,v4l2h264dec:NONE,v4l2h265dec:NONE",
           FALSE);
  if (!gtk_init_check(NULL, NULL)) {
    fprintf(stderr, "edit-webkit: no display to draw on\n");
    return 1;
  }

  WebKitSettings *settings = webkit_settings_new();
  webkit_settings_set_enable_webgl(settings, TRUE);
  webkit_settings_set_hardware_acceleration_policy(settings, cpu ? WEBKIT_HARDWARE_ACCELERATION_POLICY_NEVER : WEBKIT_HARDWARE_ACCELERATION_POLICY_ALWAYS);
  webkit_settings_set_media_playback_requires_user_gesture(settings, FALSE);
  webkit_settings_set_enable_page_cache(settings, FALSE);
  // Chrome's faces for the generic families and an unknown one (measured beside it here, Dec 3).
  webkit_settings_set_default_font_family(settings, "Times New Roman");
  webkit_settings_set_serif_font_family(settings, "Times New Roman");
  webkit_settings_set_sans_serif_font_family(settings, "Arial");
  webkit_settings_set_cursive_font_family(settings, "Times New Roman");
  webkit_settings_set_fantasy_font_family(settings, "Times New Roman");
  WebKitFeatureList *features = webkit_settings_get_all_features();
  for (gsize at = 0; at < webkit_feature_list_get_length(features); at++) {
    WebKitFeature *feature = webkit_feature_list_get(features, at);
    const char *key = webkit_feature_get_identifier(feature);
    if (strcmp(key, "CanvasFilters") == 0) webkit_settings_set_feature_enabled(settings, feature, TRUE);
    if (strcmp(key, "HiddenPageDOMTimerThrottling") == 0 || strcmp(key, "PageVisibilityBasedProcessSuppression") == 0 || strcmp(key, "DOMTimersThrottling") == 0)
      webkit_settings_set_feature_enabled(settings, feature, FALSE);
  }
  webkit_feature_list_unref(features);

  WebKitUserContentManager *content = webkit_user_content_manager_new();
  webkit_user_content_manager_add_script(content, webkit_user_script_new(edit_webkit_shim, WEBKIT_USER_CONTENT_INJECT_ALL_FRAMES, WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_START, NULL, NULL));
  // A video the page hides, laid out unseen (the shim marks it): WebKitGTK draws a video it hasn't laid out as nothing.
  webkit_user_content_manager_add_style_sheet(content, webkit_user_style_sheet_new(
    "video[data-edit-unseen]{display:block!important;position:fixed!important;left:0!important;top:0!important;width:2px!important;"
    "height:2px!important;margin:0!important;transform:none!important;opacity:0!important;visibility:visible!important;"
    "pointer-events:none!important;z-index:-2147483647!important}",
    WEBKIT_USER_CONTENT_INJECT_ALL_FRAMES, WEBKIT_USER_STYLE_LEVEL_USER, NULL, NULL));
  view = WEBKIT_WEB_VIEW(g_object_new(WEBKIT_TYPE_WEB_VIEW, "settings", settings, "user-content-manager", content, NULL));
  // Nothing behind the page: what it leaves unpainted is see-through, as Chrome's renders.
  GdkRGBA clear = {0, 0, 0, 0};
  webkit_web_view_set_background_color(view, &clear);
  g_signal_connect(view, "load-changed", G_CALLBACK(load_changed), NULL);
  g_signal_connect(view, "load-failed", G_CALLBACK(load_failed_cb), NULL);
  g_signal_connect(view, "web-process-terminated", G_CALLBACK(terminated), NULL);

  // Never on screen, mapped, so WebKit counts the page visible and its animation frames run.
  win = g_object_new(edit_hidden_get_type(), "type", GTK_WINDOW_TOPLEVEL, NULL);
  gtk_container_add(GTK_CONTAINER(win), GTK_WIDGET(view));
  resize(width, height);
  gtk_widget_show_all(win);
  webkit_web_view_load_uri(view, "about:blank");

  // It ends when stdin closes, so a server that goes leaves none running.
  pending = g_string_new(NULL);
  GIOChannel *in = g_io_channel_unix_new(0);
  g_io_add_watch(in, G_IO_IN | G_IO_HUP | G_IO_ERR, readable, NULL);
  gtk_main();
  return 0;
}
