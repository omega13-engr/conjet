using DotNet.Testcontainers.Builders;
using DotNet.Testcontainers.Configurations;


var image = args[0];
var prefix = args[1];
using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(24));

await using var network = new NetworkBuilder().WithName(prefix + "-net").WithDriver(NetworkDriver.Bridge).Build();
await network.CreateAsync(timeout.Token);
await using var server = new ContainerBuilder().WithImage(image)
    .WithName(prefix + "-server").WithNetwork(network).WithNetworkAliases("fixture-peer")
    .WithCommand("/bin/sh", "-ec", args[2])
    .WithWaitStrategy(Wait.ForUnixContainer().UntilMessageIsLogged("conjet-fixture-ready"))
    .Build();
await using var client = new ContainerBuilder().WithImage(image)
    .WithName(prefix + "-client").WithNetwork(network).WithCommand("/bin/sleep", "45")
    .Build();
await server.StartAsync(timeout.Token);
await client.StartAsync(timeout.Token);
var result = await client.ExecAsync(new [] { "/bin/sh", "-ec", args[3] }, timeout.Token);
if (result.ExitCode != 19 || result.Stdout != "conjet-sdk-canary\n" || result.Stderr != "")
{
    throw new InvalidOperationException("Unexpected Testcontainers exec result: " + result);
}
Console.WriteLine("fixture-complete");
