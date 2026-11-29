import java.net.InetAddress;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.security.Security;
import java.time.Duration;

public class DnsProbe {
    public static void main(String[] args) throws Exception {
        String host = args[0];
        String expected = args[1];
        Security.setProperty("networkaddress.cache.ttl", "0");
        try (HttpClient client = HttpClient.newBuilder()
                .connectTimeout(Duration.ofSeconds(2)).version(HttpClient.Version.HTTP_1_1).build()) {
            for (int index = 0; index < 100; index++) {
                InetAddress[] addresses = InetAddress.getAllByName(host);
                if (addresses.length != 1 || !expected.equals(addresses[0].getHostAddress())) {
                    throw new IllegalStateException("unexpected JVM resolver result for " + host);
                }
                var request = HttpRequest.newBuilder(URI.create(
                        "http://" + host + ":8080/echo?index=" + index))
                        .timeout(Duration.ofSeconds(2)).build();
                var reply = client.send(request, HttpResponse.BodyHandlers.ofString());
                if (reply.statusCode() != 200 || !reply.body().equals("neutral-dns:" + index + "\n")) {
                    throw new IllegalStateException("unexpected HTTP response for index " + index);
                }
                Thread.sleep(20);
            }
        }
        System.out.println("java=100;dns=verified");
    }
}
