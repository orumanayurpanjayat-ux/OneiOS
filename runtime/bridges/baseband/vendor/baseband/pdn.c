// SPDX-License-Identifier: MIT
// The session owns the worker. Only that worker touches the WDS handle, the
// transport and the network snapshot. A change of epoch cancels every phase
// (including an already-established call) before a new owner can use mux 8.
#include "pdn.h"
#include "pdn_net.h"
#include "../qmi/qmux_proxy.h"

#include <arpa/inet.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { PDN_MUX_ID = QMUX_DATA_MUX_BASE + 1, APN_SIZE = 101, ATTEMPTS = 3 };
struct attach {
    int sub;
    bool sole;
    char apn[APN_SIZE];
};

struct br_pdn {
    pthread_mutex_t mu;
    pthread_cond_t changed;
    pthread_t worker;
    struct br_pdn_net guest_net;
    char *scratch;
    unsigned slot;
    struct attach by_slot[2];
    bool radio, enabled, guest, stopping, busy, release_failed;
    uint64_t epoch;
};

// Only the attach APN TLV, never a printable substring of another field.
// Accept plain and length-prefixed network names, including single labels.
static bool parse_apn(const uint8_t *v, size_t n, char out[APN_SIZE]) {
    if (!v || !n) return false;
    if (v[0] == n - 1) { ++v; --n; }
    if (!n || n >= APN_SIZE) return false;
    size_t label = 0;
    for (size_t i = 0; i < n; ++i) {
        uint8_t c = v[i];
        if (c == '.') {
            if (!label || v[i - 1] == '-') return false;
            label = 0;
            continue;
        }
        bool alnum = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9');
        if ((!alnum && !(c == '-' && label)) || ++label > 63) return false;
    }
    if (!label || v[n - 1] == '-') return false;
    memcpy(out, v, n);
    out[n] = 0;
    return true;
}

// Called with mu held. Do not infer a choice from which proxy spoke first.
static const struct attach *wanted(const br_pdn *p) {
    if (!p->enabled || !p->radio || p->stopping || p->guest || p->release_failed) return NULL;
    if (p->slot) {
        const struct attach *a = &p->by_slot[p->slot - 1];
        return a->apn[0] ? a : NULL;
    }
    for (unsigned i = 0; i < 2; i++)
        if (p->by_slot[i].sole && p->by_slot[i].apn[0]) return &p->by_slot[i];
    return NULL;
}

static void advance(br_pdn *p) {
    p->epoch++;
    pthread_cond_broadcast(&p->changed);
}

// Wait for cancellation, optionally with a monotonic deadline. Zero only
// checks ownership. No radio command is issued while the mutex is held.
static bool cancelled(br_pdn *p, uint64_t epoch, int seconds) {
    struct timespec until;
    if (seconds > 0) {
        clock_gettime(CLOCK_MONOTONIC, &until);
        until.tv_sec += seconds;
    }
    pthread_mutex_lock(&p->mu);
    while (seconds && p->epoch == epoch) {
        int rc = seconds < 0 ? pthread_cond_wait(&p->changed, &p->mu)
                             : pthread_cond_timedwait(&p->changed, &p->mu, &until);
        if (rc) break;
    }
    bool stop = p->epoch != epoch;
    pthread_mutex_unlock(&p->mu);
    return stop;
}

static bool usable_ip(const qmi_wds_settings *s) {
    struct in_addr ip;
    return s->have_ipv4 && inet_pton(AF_INET, s->ipv4, &ip) == 1 && ip.s_addr && ip.s_addr != INADDR_NONE;
}

static void host_call(br_pdn *p, uint64_t epoch, const struct attach *a) {
    for (unsigned attempt = 1; attempt <= ATTEMPTS; ++attempt) {
        if (cancelled(p, epoch, attempt == 1 ? 0 : 60)) return;
        uint16_t err = 0;
        int rc = 0;
        qmi_transport *t = qmi_qrtr_open();
        // qmi_client_open consumes t even on failure.
        qmi_client *c = t ? qmi_client_open(t, QMI_SVC_WDS, 1000, &rc) : NULL;
        if (!c) {
            fprintf(stderr, "pdn: WDS unavailable (%d), attempt %u\n", t ? rc : -errno, attempt);
            continue;
        }
        struct br_pdn_net net = {0};
        qmi_wds_started handle = {0};
        bool started = false, up = false, setup_failed = false;
        const char *step = "bind subscription";
        if (cancelled(p, epoch, 0) || qmi_bind_subscription(c, a->sub, &err)) goto release;
        step = "bind mux";
        if (cancelled(p, epoch, 0) || qmi_wds_bind_mux_data_port(c, 4, 1, PDN_MUX_ID, &err)) goto release;
        step = "StartNetwork";
        if (cancelled(p, epoch, 0) || qmi_wds_start_network(c, 0, a->apn, 0, &handle, &err)) goto release;
        started = true;
        step = "GetCurrentSettings";
        for (unsigned i = 0; i < 30; ++i) {
            qmi_wds_settings settings = {0};
            if (cancelled(p, epoch, i ? 2 : 0)) break;
            if (qmi_wds_get_current_settings(c, &settings, &err) || !usable_ip(&settings)) continue;
            if (cancelled(p, epoch, 0)) break;
            if (br_pdn_net_apply(&net, &settings, p->scratch)) {
                setup_failed = true;
                fprintf(stderr, "pdn: rmnet setup failed (%d)\n", errno);
                break;
            }
            up = true;
            fprintf(stderr, "pdn: PDN up on %s, subscription %d\n", PDN_NETDEV, a->sub);
            cancelled(p, epoch, -1);
            break;
        }
    release:
        if (!up && !setup_failed && !cancelled(p, epoch, 0))
            fprintf(stderr, "pdn: %s failed (QMI 0x%04x), attempt %u\n", step, err, attempt);
        br_pdn_net_restore(&net);
        // Even cancellation between StartNetwork and GetCurrentSettings,
        // or a failed setup, must stop the exact handle on its owning client.
        bool failed = started && qmi_wds_stop_network(c, handle.handle, &err);
        qmi_client_close(c);
        if (failed) {
            fprintf(stderr, "pdn: StopNetwork failed (QMI 0x%04x), mux unavailable\n", err);
            pthread_mutex_lock(&p->mu);
            p->release_failed = true;
            pthread_mutex_unlock(&p->mu);
            return;
        }
        if (started) fprintf(stderr, "pdn: host bearer released\n");
        if (up) return;
    }
}

static void *pdn_thread(void *opaque) {
    br_pdn *p = opaque;
    pthread_mutex_lock(&p->mu);
    uint64_t done = 0;
    while (!p->stopping) {
        const struct attach *a = wanted(p);
        if (!a || done == p->epoch) {
            pthread_cond_wait(&p->changed, &p->mu);
            continue;
        }
        struct attach current = *a;
        done = p->epoch;
        p->busy = true;
        pthread_mutex_unlock(&p->mu);
        host_call(p, done, &current);
        pthread_mutex_lock(&p->mu);
        p->busy = false;
        pthread_cond_broadcast(&p->changed);
    }
    pthread_mutex_unlock(&p->mu);
    return NULL;
}

br_pdn *br_pdn_create(const char *scratch, bool radio, bool enabled, unsigned slot) {
    if (!scratch || !*scratch || slot > 2) return NULL;
    br_pdn *p = calloc(1, sizeof *p);
    if (!p) return NULL;
    p->radio = radio;
    p->enabled = enabled;
    p->slot = slot;
    p->scratch = strdup(scratch);
    if (!p->scratch || pthread_mutex_init(&p->mu, NULL)) goto fail;
    pthread_condattr_t attr;
    if (pthread_condattr_init(&attr)) goto mutex;
    int rc = pthread_condattr_setclock(&attr, CLOCK_MONOTONIC);
    if (!rc) rc = pthread_cond_init(&p->changed, &attr);
    pthread_condattr_destroy(&attr);
    if (rc) goto mutex;
    if (!pthread_create(&p->worker, NULL, pdn_thread, p)) return p;
    pthread_cond_destroy(&p->changed);
mutex:
    pthread_mutex_destroy(&p->mu);
fail:
    free(p->scratch);
    free(p);
    return NULL;
}

bool br_pdn_note_attach(br_pdn *p, int sub, unsigned slot, bool sole, const uint8_t *v, size_t n) {
    struct attach a = { .sub = sub, .sole = sole };
    if (!p || sub < 0 || sub > 1 || !slot || slot > 2 || !parse_apn(v, n, a.apn)) return false;
    pthread_mutex_lock(&p->mu);
    struct attach *old = &p->by_slot[slot - 1];
    if (!p->radio || p->guest || p->stopping ||
        (old->sub == sub && old->sole == sole && !strcmp(old->apn, a.apn))) {
        pthread_mutex_unlock(&p->mu);
        return false;
    }
    const struct attach *previous = wanted(p);
    struct attach *other = &p->by_slot[2 - slot];
    if (sole || other->sub == sub) memset(other, 0, sizeof *other);
    else other->sole = false;
    *old = a;
    if (previous != wanted(p) || previous == old) advance(p);
    pthread_mutex_unlock(&p->mu);
    return true;
}

void br_pdn_configure(br_pdn *p, bool radio, bool enabled, unsigned slot) {
    if (!p || slot > 2) return;
    pthread_mutex_lock(&p->mu);
    if (p->radio != radio || p->enabled != enabled || p->slot != slot) {
        if (!radio) memset(p->by_slot, 0, sizeof p->by_slot);
        if (!radio || !enabled || slot != p->slot) br_pdn_net_restore(&p->guest_net);
        p->radio = radio;
        p->enabled = enabled;
        p->slot = slot;
        advance(p);
    }
    pthread_mutex_unlock(&p->mu);
}

bool br_pdn_guest_start(br_pdn *p) {
    if (!p) return true;
    pthread_mutex_lock(&p->mu);
    if (p->radio && p->enabled && !p->guest) {
        p->guest = true;
        advance(p);
    }
    while (p->busy) pthread_cond_wait(&p->changed, &p->mu);
    bool ok = p->guest && p->radio && p->enabled && !p->release_failed && !p->stopping;
    pthread_mutex_unlock(&p->mu);
    return ok;
}

// Only a successful guest StartNetwork on mux 8 needs the guest link.
// Never raise arbitrary rmnet interfaces in response to an IP packet.
void br_pdn_guest_link(br_pdn *p, bool up) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    if (!up) br_pdn_net_restore(&p->guest_net);
    else if (p->guest && !p->busy && !p->release_failed && p->radio && p->enabled &&
             !p->guest_net.state && br_pdn_net_guest_up(&p->guest_net))
        fprintf(stderr, "pdn: guest link unavailable (%d)\n", errno);
    pthread_mutex_unlock(&p->mu);
}

void br_pdn_destroy(br_pdn *p) {
    if (!p) return;
    pthread_mutex_lock(&p->mu);
    p->stopping = true;
    advance(p);
    pthread_mutex_unlock(&p->mu);
    pthread_join(p->worker, NULL);
    br_pdn_net_restore(&p->guest_net);
    pthread_cond_destroy(&p->changed);
    pthread_mutex_destroy(&p->mu);
    free(p->scratch);
    free(p);
}
