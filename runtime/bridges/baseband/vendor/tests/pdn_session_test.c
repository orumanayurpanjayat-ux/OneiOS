// SPDX-License-Identifier: MIT
// Real QMUX endpoints and reader threads on simulated QRTR. Replace only the
// host WDS and network operations so setup can be paused at a specific step.
#define _GNU_SOURCE
#include <assert.h>
#include <unistd.h>
#include "../qmi/qmux_proxy.c"
#include "../baseband/pdn_net.h"

qmi_transport *br_bb_sim_open(void *ctx);
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t event = PTHREAD_COND_INITIALIZER;
static unsigned starts, stops, applies, restores, closes, binds;
static int subscription;
static bool pause_start, fail_bind, fail_stop, fail_apply;
static qmi_transport transport;
static qmi_client *const client_token = (qmi_client *)&transport;

static void wait_for(unsigned *value, unsigned min) {
    pthread_mutex_lock(&lock);
    while (*value < min) pthread_cond_wait(&event, &lock);
    pthread_mutex_unlock(&lock);
}

static void signal_count(unsigned *value) {
    pthread_mutex_lock(&lock);
    ++*value;
    pthread_cond_broadcast(&event);
    pthread_mutex_unlock(&lock);
}

static qmi_transport *fake_open(void) { return &transport; }
static qmi_client *fake_client(qmi_transport *t, unsigned service, unsigned ms, int *err) {
    assert(t == &transport && service == QMI_SVC_WDS && ms && err);
    return client_token;
}
static void fake_close(qmi_client *c) {
    assert(c == client_token);
    signal_count(&closes);
}
static int fake_bind(qmi_client *c, int sub, uint16_t *err) {
    assert(c == client_token && err);
    subscription = sub;
    signal_count(&binds);
    return fail_bind ? -1 : 0;
}
static int fake_mux(qmi_client *c, uint32_t type, uint32_t iface, int mux, uint16_t *err) {
    assert(c == client_token && type == 4 && iface == 1 && mux == 8 && err);
    return 0;
}
static int fake_start(qmi_client *c, int profile, const char *apn, int family, qmi_wds_started *out, uint16_t *err) {
    assert(c == client_token && !profile && !family && err);
    assert(!strcmp(apn, subscription ? "internet" : "broadband"));
    pthread_mutex_lock(&lock);
    out->handle = ++starts;
    pthread_cond_broadcast(&event);
    while (pause_start) pthread_cond_wait(&event, &lock);
    pthread_mutex_unlock(&lock);
    return 0;
}
static int fake_settings(qmi_client *c, qmi_wds_settings *s, uint16_t *err) {
    assert(c == client_token && err);
    *s = (qmi_wds_settings){ .have_ipv4 = true, .ipv4 = "192.0.2.3" };
    return 0;
}
static int fake_stop(qmi_client *c, uint32_t handle, uint16_t *err) {
    assert(c == client_token && handle == starts && err);
    signal_count(&stops);
    return fail_stop ? -1 : 0;
}

int br_pdn_net_apply(struct br_pdn_net *net, const qmi_wds_settings *s, const char *scratch) {
    assert(!net->state && s->have_ipv4 && !strcmp(scratch, "/mock"));
    if (fail_apply) { errno = EIO; return -1; }
    net->state = (struct br_pdn_state *)&transport;
    signal_count(&applies);
    return 0;
}
int br_pdn_net_guest_up(struct br_pdn_net *net) {
    assert(!net->state);
    net->state = (struct br_pdn_state *)&transport;
    return 0;
}
void br_pdn_net_restore(struct br_pdn_net *net) {
    if (net->state) signal_count(&restores);
    net->state = NULL;
}

#define qmi_qrtr_open fake_open
#define qmi_client_open fake_client
#define qmi_client_close fake_close
#define qmi_bind_subscription fake_bind
#define qmi_wds_bind_mux_data_port fake_mux
#define qmi_wds_start_network fake_start
#define qmi_wds_get_current_settings fake_settings
#define qmi_wds_stop_network fake_stop
#include "../baseband/pdn.c"

static void discard(void *ctx, const uint8_t *f, size_t n) { (void)ctx; (void)f; (void)n; }

static qmux_proxy *proxy(br_pdn *p, int bind) {
    qmux_proxy_config cfg;
    qmux_proxy_config_default(&cfg);
    cfg.open_transport = br_bb_sim_open;
    cfg.bind_subscription = bind;
    cfg.pdn = p;
    qmux_proxy *q = qmux_proxy_create(&cfg, discard, NULL);
    assert(q);
    return q;
}

static void *guest_request(void *data) {
    assert(br_pdn_guest_start(data));
    return NULL;
}

static void test_interfaces(void) {
    br_pdn *p = br_pdn_create("/mock", true, true, 0);
    assert(p);
    qmux_proxy *first = proxy(p, QMUX_BIND_AUTO);
    qmux_proxy *second = proxy(p, QMUX_BIND_OTHER);
    qmux_proxy *watcher = proxy(NULL, QMUX_BIND_AUTO);
    // The simulator has a GW secondary subscription in physical slot 1.
    assert(first->bind == 1 && first->slot_for_sub[1] == 1 && first->single_card);
    client wds = { .service = QMI_SVC_WDS, .wds_sub = first->bind };
    qmi_buf ind;
    qmi_msg_begin(&ind, QMI_INDICATION, 0, 0xa5);
    qmi_tlv(&ind, 0x10, "internet", 8);
    qmi_msg_end(&ind);
    pthread_mutex_lock(&first->mu);
    modem_packet(first, &wds, ind.data, ind.size);
    pthread_mutex_unlock(&first->mu);
    wait_for(&applies, 1);
    qmux_proxy_destroy(second);
    qmux_proxy_destroy(watcher);
    qmux_proxy_destroy(first);
    assert(subscription == 1 && starts == 1 && !stops && !restores);
    assert(br_pdn_guest_start(p));
    assert(stops == 1 && restores == 1 && closes == 1);
    assert(!br_pdn_note_attach(p, 1, 1, true, (const uint8_t *)"internet", 8));
    br_pdn_guest_link(p, true);
    br_pdn_configure(p, true, false, 1);
    assert(!br_pdn_guest_start(p) && restores == 2);
    br_pdn_destroy(p);
    assert(stops == 1 && restores == 2);
}

static void test_selection(void) {
    br_pdn *p = br_pdn_create("/mock", true, false, 0);
    assert(p);
    assert(br_pdn_note_attach(p, 1, 1, false, (const uint8_t *)"internet", 8));
    assert(br_pdn_note_attach(p, 0, 2, false, (const uint8_t *)"broadband", 9));
    assert(!br_pdn_guest_start(p));
    br_pdn_configure(p, true, true, 0);
    pthread_mutex_lock(&p->mu);
    assert(!wanted(p));  // Two SIMs, no selection.
    pthread_mutex_unlock(&p->mu);
    br_pdn_configure(p, true, true, 2);
    wait_for(&applies, 2);
    assert(subscription == 0);
    br_pdn_configure(p, true, true, 1);
    wait_for(&applies, 3);
    assert(subscription == 1 && stops == 2);
    br_pdn_configure(p, true, false, 1);
    wait_for(&closes, 3);
    assert(stops == 3);
    br_pdn_configure(p, true, true, 1);
    wait_for(&applies, 4);
    br_pdn_configure(p, false, true, 1);
    wait_for(&closes, 4);
    assert(!br_pdn_guest_start(p));
    br_pdn_destroy(p);
    assert(starts == 4 && stops == starts);
}

static br_pdn *connecting(void) {
    br_pdn *p = br_pdn_create("/mock", true, true, 1);
    assert(p && br_pdn_note_attach(p, 1, 1, true, (const uint8_t *)"internet", 8));
    return p;
}

static void test_preemption(void) {
    pause_start = true;
    br_pdn *p = connecting();
    wait_for(&starts, 5);
    pthread_t guest;
    assert(!pthread_create(&guest, NULL, guest_request, p));
    pthread_mutex_lock(&p->mu);
    while (!p->guest) pthread_cond_wait(&p->changed, &p->mu);
    assert(p->busy);
    pthread_mutex_unlock(&p->mu);
    pthread_mutex_lock(&lock);
    pause_start = false;
    pthread_cond_broadcast(&event);
    pthread_mutex_unlock(&lock);
    pthread_join(guest, NULL);
    br_pdn_destroy(p);
    assert(applies == 4 && starts == 5 && stops == 5 && closes == 5);

    fail_bind = true;
    p = connecting();
    wait_for(&closes, 6);
    br_pdn_destroy(p);
    assert(starts == 5 && binds == 6);
    fail_bind = false;
    fail_apply = true;
    p = connecting();
    wait_for(&closes, 7);
    br_pdn_destroy(p);
    assert(stops == 6);
    fail_apply = false;
    fail_stop = true;
    p = connecting();
    wait_for(&applies, 5);
    assert(!br_pdn_guest_start(p));
    br_pdn_destroy(p);
    assert(stops == 7 && closes == 8);
    fail_stop = false;
    p = connecting();
    wait_for(&applies, 6);
    br_pdn_destroy(p);
    assert(starts == 8 && stops == 8 && closes == 9);
}

int main(void) {
    alarm(15);
    assert(qmi_wds_subscription_id(0) == 1 && qmi_wds_subscription_id(1) == 2);
    assert(qmi_wds_subscription_id(-1) < 0 && qmi_wds_subscription_id(2) < 0);
    char apn[APN_SIZE];
    assert(parse_apn((const uint8_t *)"internet", 8, apn) && !strcmp(apn, "internet"));
    assert(parse_apn((const uint8_t *)"broadband", 9, apn) && !strcmp(apn, "broadband"));
    assert(parse_apn((const uint8_t *)"\017internet.mts.ru", 16, apn) && !strcmp(apn, "internet.mts.ru"));
    assert(!parse_apn(NULL, 0, apn));
    assert(!parse_apn((const uint8_t *)"abc..def", 8, apn));
    assert(!parse_apn((const uint8_t *)"-bad", 4, apn));
    assert(!parse_apn((const uint8_t *)"apn\0bad", 7, apn));
    assert(!parse_apn((const uint8_t *)"\010short", 6, apn));
    test_interfaces();
    test_selection();
    test_preemption();
    puts("PDN session tests passed");
}
