package xyz.doikki.videoplayer.player;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

public class HttpRangeForegroundStartupGateTest {
    private static final long TOTAL_BYTES = 8L;
    private static final int WINDOW_BYTES = 4;

    private ServerSocket serverSocket;
    private ExecutorService serverExecutor;

    @Before
    public void setUp() throws IOException {
        serverSocket = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"));
        serverSocket.setSoTimeout(5_000);
        serverExecutor = Executors.newSingleThreadExecutor();
    }

    @After
    public void tearDown() throws IOException {
        if (serverSocket != null) {
            serverSocket.close();
        }
        if (serverExecutor != null) {
            serverExecutor.shutdownNow();
        }
    }

    @Test
    public void fillsTwoContiguousWindowsBeforeReturningFirstDecoderRead() throws Exception {
        AtomicInteger requests = new AtomicInteger();
        Future<?> server = serverExecutor.submit(() -> serveTwoWindows(requests));
        HttpRangeMediaDataSource source = HttpRangeMediaDataSource
                .createForSystemStreamingPlayback(
                        "http://127.0.0.1:" + serverSocket.getLocalPort() + "/video", null);
        setLongField(source, "defaultWindowSize", WINDOW_BYTES);
        setLongField(source, "maxWindowSize", WINDOW_BYTES);
        setLongField(source, "prefetchWindowSize", WINDOW_BYTES);
        setLongField(source, "startBufferBytes", 2L * WINDOW_BYTES);
        setLongField(source, "cacheLimitBytes", TOTAL_BYTES);
        setLongField(source, "playbackStartBufferTargetSnapshot", 2L * WINDOW_BYTES);
        source.setForegroundStartupGateEnabled(true);

        byte[] firstByte = new byte[1];
        try {
            assertEquals(1, source.readAt(0L, firstByte, 0, firstByte.length));
            assertEquals(0, firstByte[0]);
            assertTrue("both contiguous windows satisfy startup",
                    source.isStartupBufferGateSatisfied());
            assertTrue("one consumed byte advances the measured anchor",
                    source.getBufferedAheadBytes() >= 2L * WINDOW_BYTES - 1L);
            server.get(5L, TimeUnit.SECONDS);
        } finally {
            source.close();
        }
        assertEquals("startup pulls exactly the two contiguous windows", 2, requests.get());
    }

    private void serveTwoWindows(AtomicInteger requests) {
        try {
            for (int index = 0; index < 2; index++) {
                try (Socket socket = serverSocket.accept()) {
                    long start = readRangeStart(socket);
                    long end = Math.min(TOTAL_BYTES - 1L, start + WINDOW_BYTES - 1L);
                    byte[] body = new byte[(int) (end - start + 1L)];
                    for (int offset = 0; offset < body.length; offset++) {
                        body[offset] = (byte) (start + offset);
                    }
                    OutputStream output = socket.getOutputStream();
                    String headers = "HTTP/1.1 206 Partial Content\r\n"
                            + "Content-Range: bytes " + start + "-" + end + "/"
                            + TOTAL_BYTES + "\r\n"
                            + "Content-Length: " + body.length + "\r\n"
                            + "Connection: close\r\n\r\n";
                    output.write(headers.getBytes(StandardCharsets.US_ASCII));
                    output.write(body);
                    output.flush();
                    requests.incrementAndGet();
                }
            }
        } catch (IOException error) {
            if (!serverSocket.isClosed()) {
                throw new AssertionError(error);
            }
        }
    }

    private static long readRangeStart(Socket socket) throws IOException {
        BufferedReader reader = new BufferedReader(new InputStreamReader(
                socket.getInputStream(), StandardCharsets.US_ASCII));
        for (String line = reader.readLine(); line != null && !line.isEmpty();
             line = reader.readLine()) {
            if (line.regionMatches(true, 0, "Range:", 0, 6)) {
                String value = line.substring(6).trim();
                int equals = value.indexOf('=');
                int dash = value.indexOf('-');
                return Long.parseLong(value.substring(equals + 1, dash));
            }
        }
        throw new IOException("Request omitted Range header");
    }

    private static void setLongField(Object target, String name, long value) throws Exception {
        java.lang.reflect.Field field = target.getClass().getDeclaredField(name);
        field.setAccessible(true);
        field.setLong(target, value);
    }
}
