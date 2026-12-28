#include <android/native_window.h>
#include <android/native_window_jni.h>
#include <jni.h>
#include <stdint.h>
#include <stdlib.h>

extern void *player_open(void *window, const char *files);
extern int player_draw(void *host, double seconds, int w, int h, float scale);
extern void player_touch(void *host, int id, int phase, float x, float y);
extern void player_gravity(void *host, float x, float y, float z);
extern void player_suspend(void *host);
extern void player_close(void *host);

typedef struct Session {
    void *host;
    ANativeWindow *window;
} Session;

static Session *session_from(jlong handle) {
    return (Session *)(intptr_t)handle;
}

JNIEXPORT jlong JNICALL Java_org_mauri_engine_GameActivity_open(JNIEnv *env, jclass cls,
                                                                jobject surface, jstring files) {
    (void)cls;
    if (surface == NULL || files == NULL) {
        return 0;
    }

    Session *session = malloc(sizeof *session);
    if (session == NULL) {
        return 0;
    }

    ANativeWindow *window = ANativeWindow_fromSurface(env, surface);
    if (window == NULL) {
        free(session);
        return 0;
    }

    const char *path = (*env)->GetStringUTFChars(env, files, NULL);
    if (path == NULL) {
        ANativeWindow_release(window);
        free(session);
        return 0;
    }

    void *host = player_open(window, path);
    (*env)->ReleaseStringUTFChars(env, files, path);
    if (host == NULL) {
        ANativeWindow_release(window);
        free(session);
        return 0;
    }

    session->host = host;
    session->window = window;
    return (jlong)(intptr_t)session;
}

JNIEXPORT jint JNICALL Java_org_mauri_engine_GameActivity_draw(JNIEnv *env, jclass cls,
                                                               jlong host, jdouble seconds,
                                                               jint w, jint h, jfloat scale) {
    (void)env;
    (void)cls;
    Session *session = session_from(host);
    if (session == NULL) {
        return -1;
    }
    return (jint)player_draw(session->host, (double)seconds, (int)w, (int)h, (float)scale);
}

JNIEXPORT void JNICALL Java_org_mauri_engine_GameActivity_touch(JNIEnv *env, jclass cls,
                                                                jlong host, jint id, jint phase,
                                                                jfloat x, jfloat y) {
    (void)env;
    (void)cls;
    Session *session = session_from(host);
    if (session != NULL) {
        player_touch(session->host, (int)id, (int)phase, (float)x, (float)y);
    }
}

JNIEXPORT void JNICALL Java_org_mauri_engine_GameActivity_gravity(JNIEnv *env, jclass cls,
                                                                  jlong host, jfloat x,
                                                                  jfloat y, jfloat z) {
    (void)env;
    (void)cls;
    Session *session = session_from(host);
    if (session != NULL) {
        player_gravity(session->host, (float)x, (float)y, (float)z);
    }
}

JNIEXPORT void JNICALL Java_org_mauri_engine_GameActivity_suspend(JNIEnv *env, jclass cls,
                                                                  jlong host) {
    (void)env;
    (void)cls;
    Session *session = session_from(host);
    if (session != NULL) {
        player_suspend(session->host);
    }
}

JNIEXPORT void JNICALL Java_org_mauri_engine_GameActivity_close(JNIEnv *env, jclass cls,
                                                                jlong host) {
    (void)env;
    (void)cls;
    Session *session = session_from(host);
    if (session == NULL) {
        return;
    }
    player_close(session->host);
    ANativeWindow_release(session->window);
    free(session);
}
