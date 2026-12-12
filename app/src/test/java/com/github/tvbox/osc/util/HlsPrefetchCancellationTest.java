package com.github.tvbox.osc.util;

import org.junit.Test;

import java.io.IOException;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.Collections;
import java.util.Map;
import java.util.concurrent.FutureTask;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;

import okhttp3.Call;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.Response;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

public class HlsPrefetchCancellationTest {
    @Test
    public void headerDeadlineDoesNotCancelAHealthySlowBody() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
            Future<?> response = executor.submit(() -> {
                try (Socket socket = server.accept()) {
                    OutputStream output = socket.getOutputStream();
                    output.write(("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n"
                            + "Connection: close\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
                    output.flush();
                    Thread.sleep(1500L);
                    output.write('x');
                    output.flush();
                }
                return null;
            });
            Call call = new OkHttpClient.Builder().readTimeout(3L, TimeUnit.SECONDS).build()
                    .newCall(new Request.Builder().url("http://127.0.0.1:"
                            + server.getLocalPort() + "/segment.ts").build());
            try (Response headers = Proxy.executeHlsHeaders(call, 1000L)) {
                assertEquals("x", headers.body().string());
                assertFalse(call.isCanceled());
            }
            response.get(5L, TimeUnit.SECONDS);
        } finally {
            executor.shutdownNow();
        }
    }

    @Test
    public void stalledHeadersCancelTheActualCall() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
            executor.submit(() -> {
                try (Socket socket = server.accept()) {
                    Thread.sleep(700L);
                }
                return null;
            });
            Call call = new OkHttpClient().newCall(new Request.Builder()
                    .url("http://127.0.0.1:" + server.getLocalPort() + "/segment.ts").build());
            try (Response ignored = Proxy.executeHlsHeaders(call, 150L)) {
                fail("missing headers must return a recoverable error");
            } catch (IOException expected) {
                assertTrue(call.isCanceled());
            }
        } finally {
            executor.shutdownNow();
        }
    }

    @Test
    public void cancellationClosesTheNetworkCallAndPreservesAReplacement() throws Exception {
        Object oldTask = task("segment-key");
        Object replacement = task("segment-key");
        Call call = new OkHttpClient().newCall(new Request.Builder()
                .url("http://127.0.0.1/segment.ts").build());
        method(oldTask, "attach", Call.class).invoke(oldTask, call);
        Map<String, Object> inflight = inflight();
        inflight.put("segment-key", replacement);
        try {
            method(oldTask, "cancel").invoke(oldTask);
            assertTrue(call.isCanceled());
            assertTrue(future(oldTask).isCancelled());
            assertSame(replacement, inflight.get("segment-key"));
            assertFalse(future(replacement).isCancelled());
        } finally {
            inflight.clear();
        }
    }

    @Test
    public void cancelledTaskCannotAttachANewRetryCall() throws Exception {
        Object task = task("cancel-before-headers");
        method(task, "cancel").invoke(task);
        Call call = new OkHttpClient().newCall(new Request.Builder()
                .url("http://127.0.0.1/segment.ts").build());
        try {
            method(task, "attach", Call.class).invoke(task, call);
            fail("a cancelled prefetch must never restart its network request");
        } catch (InvocationTargetException expected) {
            assertTrue(expected.getCause() instanceof IOException);
            assertTrue(call.isCanceled());
        }
    }

    private static Object task(String key) throws Exception {
        Class<?> playlist = Class.forName(Proxy.class.getName() + "$HlsPlaylistState");
        Constructor<?> stateConstructor = playlist.getDeclaredConstructor(
                String.class, Map.class, java.util.List.class);
        stateConstructor.setAccessible(true);
        Object state = stateConstructor.newInstance("playlist", Collections.emptyMap(),
                Collections.singletonList("http://127.0.0.1/segment.ts"));
        Class<?> task = Class.forName(Proxy.class.getName() + "$HlsPrefetchTask");
        Constructor<?> taskConstructor = task.getDeclaredConstructor(playlist, int.class,
                String.class, String.class);
        taskConstructor.setAccessible(true);
        return taskConstructor.newInstance(state, 0, "http://127.0.0.1/segment.ts", key);
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> inflight() throws Exception {
        Field field = Proxy.class.getDeclaredField("HLS_PREFETCH_INFLIGHT");
        field.setAccessible(true);
        return (Map<String, Object>) field.get(null);
    }

    private static FutureTask<?> future(Object task) throws Exception {
        Field field = task.getClass().getDeclaredField("future");
        field.setAccessible(true);
        return (FutureTask<?>) field.get(task);
    }

    private static Method method(Object task, String name, Class<?>... arguments) throws Exception {
        Method method = task.getClass().getDeclaredMethod(name, arguments);
        method.setAccessible(true);
        return method;
    }
}
