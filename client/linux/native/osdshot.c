/* The guest agent's eyes in C (linux/agent.py loads this with ctypes; native/build.sh builds it).
 *
 * osd_grab    the screen through X's shared memory (MIT-SHM): the server writes the frame into memory the agent
 *             reads, where Pillow's grab has the frame's 8 MB sent over the X socket.
 * osd_changed whether two grabs differ over a box of at least `small` pixels (the agent's settle test).
 * osd_jpeg    the screen with the pointer drawn in, as OSWorld's server draws it, coded as JPEG (quality 95, no
 *             chroma subsampling). Each row of 8x8 blocks is coded on its own and the file has a restart marker
 *             after every row, so only the rows that changed since the last picture are coded again, and the rest
 *             are copied from it. The pixels are those of Pillow coding the whole picture.
 * osd_coder   osd_jpeg alone, with no X, for pictures made elsewhere (tests).
 *
 * Measured in the OSWorld guest on the dev machine (12-17, the host loaded: another user's job on 4 cores, load about 54, so
 * every figure swung): a grab 1 to 4 ms against Pillow's 40 to 68; the settle test 0.3 ms against 22; the JPEG of a
 * step that changed a few rows 4 to 7 ms against 55 to 90 for Pillow's grab, pointer and whole JPEG. A picture
 * that changed everywhere is coded on one thread: four (OSD_THREADS=4) came out slower there, 41 to 52 ms against
 * 9 to 28, the guest's processors being taken from it in turn.
 *
 * X11 is loaded from the system when osd_open runs (dlopen), so the library loads where there is no X at all and
 * osd_open then fails; libjpeg-turbo is linked in. A frame is width x height x 4 bytes, B G R and a pad byte, as
 * the X server keeps a 24-bit screen. */
#include <dlfcn.h>
#include <pthread.h>
#include <setjmp.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <unistd.h>

#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/extensions/XShm.h>
#include <X11/extensions/Xfixes.h>

#include <jpeglib.h>

#define QUALITY 95
#define MOST_THREADS 4
#define FEW_ROWS 12          /* no more rows than this to code: one thread, no others started */

/* ---- X11, loaded at run time ---- */
static Display *(*pXOpenDisplay)(const char *);
static int (*pXCloseDisplay)(Display *);
static int (*pXDefaultScreen)(Display *);
static Window (*pXRootWindow)(Display *, int);
static int (*pXDisplayWidth)(Display *, int);
static int (*pXDisplayHeight)(Display *, int);
static Visual *(*pXDefaultVisual)(Display *, int);
static int (*pXDefaultDepth)(Display *, int);
static int (*pXSync)(Display *, Bool);
static int (*pXFree)(void *);
static XErrorHandler (*pXSetErrorHandler)(XErrorHandler);
static Bool (*pXShmQueryExtension)(Display *);
static XImage *(*pXShmCreateImage)(Display *, Visual *, unsigned int, int, char *, XShmSegmentInfo *,
                                   unsigned int, unsigned int);
static Bool (*pXShmAttach)(Display *, XShmSegmentInfo *);
static Bool (*pXShmDetach)(Display *, XShmSegmentInfo *);
static Bool (*pXShmGetImage)(Display *, Drawable, XImage *, int, int, unsigned long);
static Bool (*pXFixesQueryExtension)(Display *, int *, int *);
static XFixesCursorImage *(*pXFixesGetCursorImage)(Display *);

static int load_x(char *err, size_t n) {
    static int loaded;
    if (loaded) return 0;
    void *x11 = dlopen("libX11.so.6", RTLD_NOW | RTLD_GLOBAL);
    void *xext = dlopen("libXext.so.6", RTLD_NOW | RTLD_GLOBAL);
    void *xfixes = dlopen("libXfixes.so.3", RTLD_NOW | RTLD_GLOBAL);
    if (!x11 || !xext) {
        snprintf(err, n, "no libX11 or libXext: %s", dlerror());
        return -1;
    }
#define GET(lib, name) if (!(*(void **)&p##name = dlsym(lib, #name))) { snprintf(err, n, "no %s", #name); return -1; }
    GET(x11, XOpenDisplay) GET(x11, XCloseDisplay) GET(x11, XDefaultScreen) GET(x11, XRootWindow)
    GET(x11, XDisplayWidth) GET(x11, XDisplayHeight) GET(x11, XDefaultVisual) GET(x11, XDefaultDepth)
    GET(x11, XSync) GET(x11, XFree) GET(x11, XSetErrorHandler)
    GET(xext, XShmQueryExtension) GET(xext, XShmCreateImage) GET(xext, XShmAttach) GET(xext, XShmDetach)
    GET(xext, XShmGetImage)
    if (xfixes) {                      /* without it no pointer is drawn, as with OSWorld's server */
        *(void **)&pXFixesQueryExtension = dlsym(xfixes, "XFixesQueryExtension");
        *(void **)&pXFixesGetCursorImage = dlsym(xfixes, "XFixesGetCursorImage");
    }
#undef GET
    loaded = 1;
    return 0;
}

static volatile int x_failed;
static int on_x_error(Display *d, XErrorEvent *e) {
    (void)d, (void)e;
    x_failed = 1;                      /* the default handler ends the process */
    return 0;
}

typedef struct {
    Display *dpy;
    Window root;
    int w, h, rows;                    /* rows: rows of 8x8 blocks */
    XImage *img;
    XShmSegmentInfo shm;
    int fixes;
    pthread_mutex_t x;                 /* one X call at a time on this connection */
    pthread_mutex_t coder;             /* one picture coded at a time */
    unsigned char *last;               /* the last picture coded, pointer drawn in */
    const unsigned char **lines;       /* the picture being coded: each pixel row, in the shot or in scratch */
    unsigned char *scratch;            /* the shot's rows under the pointer, with the pointer drawn in */
    size_t scratch_cap;
    int have_last;
    unsigned char **code;              /* each row's coded bytes, without its marker */
    size_t *len, *cap;
    unsigned char *head;               /* the file up to the scan: its height the screen's, a restart per row */
    size_t head_len;
    int threads;
    char err[256];
} osd;

static int coder_init(osd *o);

const char *osd_error(osd *o) { return o ? o->err : "no screen"; }
int osd_width(osd *o) { return o->w; }
int osd_height(osd *o) { return o->h; }

void osd_close(osd *o) {
    if (!o) return;
    if (o->dpy) {
        if (o->img) {
            pXShmDetach(o->dpy, &o->shm);
            o->img->data = NULL;
            XDestroyImage(o->img);
        }
        if (o->shm.shmaddr) shmdt(o->shm.shmaddr);
        pXCloseDisplay(o->dpy);
    }
    for (int r = 0; r < o->rows && o->code; r++) free(o->code[r]);
    free(o->code), free(o->len), free(o->cap), free(o->head), free(o->last), free(o->lines), free(o->scratch);
    free(o);
}

osd *osd_open(const char *display, char *err, int n) {
    osd *o = calloc(1, sizeof *o);
    if (!o) return NULL;
    if (load_x(o->err, sizeof o->err) < 0) goto fail;
    o->dpy = pXOpenDisplay(display);
    if (!o->dpy) { snprintf(o->err, sizeof o->err, "cannot open display %s", display ? display : ""); goto fail; }
    pXSetErrorHandler(on_x_error);
    int scr = pXDefaultScreen(o->dpy);
    o->root = pXRootWindow(o->dpy, scr);
    o->w = pXDisplayWidth(o->dpy, scr);
    o->h = pXDisplayHeight(o->dpy, scr);
    o->rows = (o->h + 7) / 8;
    Visual *v = pXDefaultVisual(o->dpy, scr);
    int depth = pXDefaultDepth(o->dpy, scr);
    if (depth != 24 || v->red_mask != 0xff0000 || v->green_mask != 0xff00 || v->blue_mask != 0xff) {
        snprintf(o->err, sizeof o->err, "screen is not 24-bit BGRX (depth %d)", depth);
        goto fail;
    }
    if (!pXShmQueryExtension(o->dpy)) { snprintf(o->err, sizeof o->err, "no MIT-SHM"); goto fail; }
    o->img = pXShmCreateImage(o->dpy, v, depth, ZPixmap, NULL, &o->shm, o->w, o->h);
    if (!o->img || o->img->bits_per_pixel != 32 || o->img->byte_order != LSBFirst) {
        snprintf(o->err, sizeof o->err, "no 32-bit shared image");
        goto fail;
    }
    o->shm.shmid = shmget(IPC_PRIVATE, (size_t)o->img->bytes_per_line * o->img->height, IPC_CREAT | 0600);
    if (o->shm.shmid < 0) { snprintf(o->err, sizeof o->err, "shmget failed"); goto fail; }
    o->shm.shmaddr = o->img->data = shmat(o->shm.shmid, NULL, 0);
    o->shm.readOnly = False;
    x_failed = 0;
    if (o->shm.shmaddr == (void *)-1 || !pXShmAttach(o->dpy, &o->shm)) {
        o->shm.shmaddr = NULL;
        shmctl(o->shm.shmid, IPC_RMID, NULL);
        snprintf(o->err, sizeof o->err, "cannot attach shared memory");
        goto fail;
    }
    pXSync(o->dpy, False);
    shmctl(o->shm.shmid, IPC_RMID, NULL);           /* freed once both sides let go of it */
    if (x_failed) { snprintf(o->err, sizeof o->err, "the X server refused the shared memory"); goto fail; }
    int ev, er;
    o->fixes = pXFixesQueryExtension && pXFixesGetCursorImage && pXFixesQueryExtension(o->dpy, &ev, &er);
    if (coder_init(o) < 0) { snprintf(o->err, sizeof o->err, "out of memory"); goto fail; }
    return o;
fail:
    if (err && n > 0) snprintf(err, n, "%s", o->err);
    osd_close(o);
    return NULL;
}

/* The coder's part of an osd: the last picture, the rows' codes, the threads (OSD_THREADS, else one). */
static int coder_init(osd *o) {
    size_t frame = (size_t)o->w * o->h * 4;
    o->rows = (o->h + 7) / 8;
    o->last = malloc(frame);
    o->lines = malloc(sizeof *o->lines * o->h);
    o->code = calloc(o->rows, sizeof *o->code);
    o->len = calloc(o->rows, sizeof *o->len), o->cap = calloc(o->rows, sizeof *o->cap);
    if (!o->last || !o->lines || !o->code || !o->len || !o->cap) return -1;
    const char *set = getenv("OSD_THREADS");          /* one unless asked for more (see the top of the file) */
    int threads = set && atoi(set) > 0 ? atoi(set) : 1;
    o->threads = threads > MOST_THREADS ? MOST_THREADS : threads;
    pthread_mutex_init(&o->x, NULL);
    pthread_mutex_init(&o->coder, NULL);
    return 0;
}

/* A coder alone, for pictures of w x h made elsewhere (tests, any machine): osd_jpeg without a pointer. */
osd *osd_coder(int w, int h) {
    osd *o = calloc(1, sizeof *o);
    if (!o) return NULL;
    o->w = w, o->h = h;
    if (coder_init(o) < 0) { osd_close(o); return NULL; }
    return o;
}

int osd_grab(osd *o, unsigned char *dst) {
    pthread_mutex_lock(&o->x);
    x_failed = 0;
    Bool ok = pXShmGetImage(o->dpy, o->root, o->img, 0, 0, AllPlanes) && !x_failed;
    if (ok) {
        size_t row = (size_t)o->w * 4;
        if ((size_t)o->img->bytes_per_line == row)
            memcpy(dst, o->img->data, row * o->h);
        else
            for (int y = 0; y < o->h; y++) memcpy(dst + y * row, o->img->data + (size_t)y * o->img->bytes_per_line, row);
    }
    pthread_mutex_unlock(&o->x);
    if (!ok) snprintf(o->err, sizeof o->err, "XShmGetImage failed");
    return ok ? 0 : -1;
}

static int row_differs(const uint32_t *a, const uint32_t *b, int w) {
    if (!memcmp(a, b, (size_t)w * 4)) return 0;
    for (int x = 0; x < w; x++)
        if ((a[x] ^ b[x]) & 0xffffff) return 1;     /* the pad byte does not count */
    return 0;
}

/* Whether a and b differ over a box at least `small` pixels in area (ImageChops.difference(a, b).getbbox()). */
int osd_changed(osd *o, const unsigned char *a8, const unsigned char *b8, long small) {
    const uint32_t *a = (const uint32_t *)a8, *b = (const uint32_t *)b8;
    int w = o->w, y0 = -1, y1 = -1, x0 = w, x1 = -1;
    for (int y = 0; y < o->h; y++)
        if (row_differs(a + (size_t)y * w, b + (size_t)y * w, w)) { y0 = y; break; }
    if (y0 < 0) return 0;
    for (int y = o->h - 1; y >= y0; y--)
        if (row_differs(a + (size_t)y * w, b + (size_t)y * w, w)) { y1 = y; break; }
    for (int y = y0; y <= y1; y++) {
        const uint32_t *ra = a + (size_t)y * w, *rb = b + (size_t)y * w;
        for (int x = 0; x < x0; x++)
            if ((ra[x] ^ rb[x]) & 0xffffff) { x0 = x; break; }
        for (int x = w - 1; x > x1; x--)
            if ((ra[x] ^ rb[x]) & 0xffffff) { x1 = x; break; }
    }
    return (long)(x1 - x0 + 1) * (y1 - y0 + 1) >= small;
}

/* Pillow's paste with a mask: in1 * (255 - m) + in2 * m, divided by 255 rounding as Pillow does. */
static inline unsigned char blend(unsigned m, unsigned in1, unsigned in2) {
    unsigned t = in1 * (255 - m) + in2 * m + 128;
    return (unsigned char)(((t >> 8) + t) >> 8);
}

/* The pointer as OSWorld's server draws it (pyxcursor, then Image.paste(cursor, (x, y), cursor)): the cursor's
 * top left at the pointer, its pixels read as bytes in memory (blue, green, red, alpha) and pasted as red, green,
 * blue under the alpha. So the cursor's blue lands in the red channel and its red in the blue one. */
/* The picture to code: o->lines[y] is pixel row y of the shot, or, under the pointer when `pointer`, that row
 * copied into o->scratch with the pointer drawn in. So no more than the pointer's rows are copied. */
static void lay_lines(osd *o, const unsigned char *shot, int px, int py, int pointer) {
    size_t stride = (size_t)o->w * 4;
    for (int y = 0; y < o->h; y++) o->lines[y] = shot + y * stride;
    if (!pointer || !o->fixes || !o->dpy) return;
    pthread_mutex_lock(&o->x);
    XFixesCursorImage *c = pXFixesGetCursorImage(o->dpy);
    pthread_mutex_unlock(&o->x);
    if (!c) return;
    int y0 = py < 0 ? 0 : py, y1 = py + c->height < o->h ? py + c->height : o->h;
    if (y0 < y1 && px < o->w && px + c->width > 0) {
        size_t need = (size_t)(y1 - y0) * stride;
        if (o->scratch_cap < need) {
            unsigned char *q = realloc(o->scratch, need);
            if (!q) { pXFree(c); return; }
            o->scratch = q, o->scratch_cap = need;
        }
        memcpy(o->scratch, shot + (size_t)y0 * stride, need);
        for (int y = y0; y < y1; y++) {
            unsigned char *line = o->scratch + (size_t)(y - y0) * stride;
            o->lines[y] = line;
            for (int cx = 0; cx < c->width; cx++) {
                int x = px + cx;
                if (x < 0 || x >= o->w) continue;
                unsigned long v = c->pixels[(size_t)(y - py) * c->width + cx];
                unsigned m = (v >> 24) & 255, r = (v >> 16) & 255, g = (v >> 8) & 255, b = v & 255;
                unsigned char *q = line + (size_t)x * 4;                      /* B G R pad */
                q[2] = blend(m, q[2], b);
                q[1] = blend(m, q[1], g);
                q[0] = blend(m, q[0], r);
            }
        }
    }
    pXFree(c);
}

struct jerr { struct jpeg_error_mgr pub; jmp_buf jump; };
static void jerr_exit(j_common_ptr c) { longjmp(((struct jerr *)c->err)->jump, 1); }

/* Code rows [r0, r1) of the frame as one picture with a restart marker after every row; hand back the file. */
static unsigned char *code_rows(osd *o, int r0, int r1, unsigned long *n) {
    struct jpeg_compress_struct c;
    struct jerr e;
    unsigned char *buf = NULL;
    *n = 0;
    memset(&c, 0, sizeof c);
    c.err = jpeg_std_error(&e.pub);
    e.pub.error_exit = jerr_exit;
    if (setjmp(e.jump)) {
        jpeg_destroy_compress(&c);
        free(buf);
        return NULL;
    }
    jpeg_create_compress(&c);
    jpeg_mem_dest(&c, &buf, n);
    int y0 = r0 * 8, y1 = r1 * 8 < o->h ? r1 * 8 : o->h;
    c.image_width = o->w;
    c.image_height = y1 - y0;
    c.input_components = 4;
    c.in_color_space = JCS_EXT_BGRX;
    jpeg_set_defaults(&c);
    jpeg_set_quality(&c, QUALITY, TRUE);
    for (int i = 0; i < c.num_components; i++) c.comp_info[i].h_samp_factor = c.comp_info[i].v_samp_factor = 1;
    c.restart_in_rows = 1;
    jpeg_start_compress(&c, TRUE);
    while (c.next_scanline < c.image_height)
        jpeg_write_scanlines(&c, (JSAMPARRAY)(o->lines + y0 + c.next_scanline), c.image_height - c.next_scanline);
    jpeg_finish_compress(&c);
    jpeg_destroy_compress(&c);
    return buf;
}

/* Where a file's scan begins (past the scan header), and the start of frame's place; 0 when not found. */
static size_t scan_start(const unsigned char *b, size_t n, size_t *sof) {
    size_t i = 2;
    while (i + 4 <= n && b[i] == 0xFF) {
        unsigned m = b[i + 1];
        size_t len = ((size_t)b[i + 2] << 8) | b[i + 3];
        if (m == 0xC0 && sof) *sof = i;
        if (m == 0xDA) return i + 2 + len;
        i += 2 + len;
    }
    return 0;
}

static int keep_row(osd *o, int r, const unsigned char *p, size_t n) {
    if (o->cap[r] < n) {
        unsigned char *q = realloc(o->code[r], n);
        if (!q) return -1;
        o->code[r] = q, o->cap[r] = n;
    }
    memcpy(o->code[r], p, n);
    o->len[r] = n;
    return 0;
}

/* Code one run of rows and keep each row's bytes; also keep the file's header once. */
static int code_run(osd *o, int r0, int r1) {
    unsigned long n;
    unsigned char *f = code_rows(o, r0, r1, &n);
    if (!f) return -1;
    size_t sof = 0, s = scan_start(f, n, &sof), end = n - 2;           /* the file ends with ff d9 */
    int r = r0, bad = !s || !sof || f[end] != 0xFF || f[end + 1] != 0xD9;
    if (!bad && !o->head) {
        unsigned char *h = malloc(s);
        if (h) {
            memcpy(h, f, s);
            h[sof + 5] = (unsigned char)(o->h >> 8), h[sof + 6] = (unsigned char)o->h;
            o->head = h, o->head_len = s;
        }
    }
    size_t at = s;
    for (size_t i = s; !bad && i + 1 < end; i++)
        if (f[i] == 0xFF && f[i + 1] >= 0xD0 && f[i + 1] <= 0xD7) {         /* data has ff only as ff 00 */
            if (r >= r1 || keep_row(o, r, f + at, i - at) < 0) bad = 1;
            r++, at = i + 2, i++;
        }
    if (!bad && (r >= r1 || keep_row(o, r, f + at, end - at) < 0)) bad = 1;
    r++;
    free(f);
    return bad || r != r1 ? -1 : 0;
}

typedef struct { osd *o; const int *rows; int n; int failed; } job;

static void *run_job(void *arg) {
    job *j = arg;
    for (int i = 0; i < j->n && !j->failed;) {
        int k = i;
        while (k + 1 < j->n && j->rows[k + 1] == j->rows[k] + 1) k++;  /* a run of rows next to each other */
        if (code_run(j->o, j->rows[i], j->rows[k] + 1) < 0) j->failed = 1;
        i = k + 1;
    }
    return NULL;
}

void osd_free(void *p) { free(p); }

/* The screen `shot` with the pointer drawn at (px, py) when `pointer`, as JPEG: the file in *out (osd_free it),
 * its length returned, -1 on failure; *coded: the rows coded again. */
long osd_jpeg(osd *o, const unsigned char *shot, int px, int py, int pointer, unsigned char **out, int *coded) {
    pthread_mutex_lock(&o->coder);
    long result = -1;
    size_t stride = (size_t)o->w * 4;
    int *redo = malloc(sizeof(int) * o->rows), n = 0;
    *out = NULL;
    if (!redo) goto done;
    lay_lines(o, shot, px, py, pointer);
    for (int r = 0; r < o->rows; r++) {
        int y1 = (r + 1) * 8 < o->h ? (r + 1) * 8 : o->h, differs = !o->have_last || !o->head;
        for (int y = r * 8; y < y1 && !differs; y++) differs = memcmp(o->lines[y], o->last + y * stride, stride) != 0;
        if (differs) redo[n++] = r;
    }
    if (n) {
        int t = n <= FEW_ROWS ? 1 : o->threads, per = (n + t - 1) / t, live[MOST_THREADS] = {0};
        job jobs[MOST_THREADS];
        pthread_t ids[MOST_THREADS];
        for (int i = 0; i < t; i++) {
            int a = i * per, b = a + per < n ? a + per : n;
            jobs[i] = (job){o, redo + (a < n ? a : n), b > a ? b - a : 0, 0};
        }
        int first = !o->head;              /* the header comes from the first job's run, before others share o */
        if (first && (run_job(&jobs[0]), jobs[0].failed || !o->head)) { o->have_last = 0; goto done; }
        for (int i = 1; i < t; i++)
            if (jobs[i].n > 0) live[i] = !pthread_create(&ids[i], NULL, run_job, &jobs[i]);
        if (!first) run_job(&jobs[0]);
        for (int i = 1; i < t; i++) {
            if (live[i]) pthread_join(ids[i], NULL);
            else if (jobs[i].n > 0) run_job(&jobs[i]);
        }
        for (int i = 0; i < t; i++)
            if (jobs[i].failed) { o->have_last = 0; goto done; }
    }
    if (!o->head) goto done;
    size_t total = o->head_len + 2;
    for (int r = 0; r < o->rows; r++) total += o->len[r] + 2;
    unsigned char *f = malloc(total), *p = f;
    if (!f) goto done;
    memcpy(p, o->head, o->head_len), p += o->head_len;
    for (int r = 0; r < o->rows; r++) {
        memcpy(p, o->code[r], o->len[r]), p += o->len[r];
        if (r < o->rows - 1) *p++ = 0xFF, *p++ = (unsigned char)(0xD0 + r % 8);
    }
    *p++ = 0xFF, *p++ = 0xD9;
    for (int i = 0; i < n; i++) {                     /* the rows coded again become the last picture's */
        int y1 = (redo[i] + 1) * 8 < o->h ? (redo[i] + 1) * 8 : o->h;
        for (int y = redo[i] * 8; y < y1; y++) memcpy(o->last + y * stride, o->lines[y], stride);
    }
    o->have_last = 1;
    *out = f, result = (long)(p - f);
    if (coded) *coded = n;
done:
    free(redo);
    pthread_mutex_unlock(&o->coder);
    return result;
}
