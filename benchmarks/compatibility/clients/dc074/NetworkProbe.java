import java.time.Duration;
import org.testcontainers.containers.GenericContainer;
import org.testcontainers.containers.Network;
import org.testcontainers.containers.wait.strategy.Wait;
import org.testcontainers.utility.DockerImageName;

class NetworkProbe {
    public static void main(String[] args) throws Exception {
        DockerImageName image = DockerImageName.parse(args[0]);
        String prefix = args[1];
        Duration timeout = Duration.ofSeconds(8);
        try (
            Network network = Network.builder()
                .createNetworkCmdModifier(command -> command.withName(prefix + "-net")).build();
            GenericContainer<?> server = new GenericContainer<>(image)
                .withCreateContainerCmdModifier(command -> command.withName(prefix + "-server"))
                .withNetwork(network).withNetworkAliases("fixture-peer")
                .withCommand("/bin/sh", "-ec", args[2])
                .waitingFor(Wait.forLogMessage(".*conjet-fixture-ready.*\\n", 1).withStartupTimeout(timeout));
            GenericContainer<?> client = new GenericContainer<>(image)
                .withCreateContainerCmdModifier(command -> command.withName(prefix + "-client"))
                .withNetwork(network).withCommand("/bin/sleep", "45")
                .waitingFor(Wait.forSuccessfulCommand("/bin/true").withStartupTimeout(timeout))
        ) {
            server.start();
            client.start();
            var result = client.execInContainer("/bin/sh", "-ec", args[3]);
            if (result.getExitCode() != 19 || !result.getStdout().equals("conjet-sdk-canary\n")
                    || !result.getStderr().isEmpty()) {
                throw new IllegalStateException("unexpected Testcontainers exec result: " + result);
            }
        }
        System.out.println("fixture-complete");
    }
}
