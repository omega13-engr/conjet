"use strict";

const assert = require("node:assert/strict");
const { createRequire } = require("node:module");

const [packageJson, image, prefix, start, check] = process.argv.slice(2);
const load = createRequire(packageJson);
assert.equal(load(packageJson).version, "12.2.2");
const { GenericContainer, Network, PullPolicy, Wait } = load("testcontainers");

async function run() {
    const network = await new Network({ nextUuid: () => prefix + "-net" }).start();
    const container = (name) => new GenericContainer(image)
        .withName(prefix + "-" + name)
        .withNetwork(network)
        .withStartupTimeout(8000)
        .withPullPolicy(PullPolicy.neverPull())
        .withAutoCleanup(false);
    let server;
    let client;
    try {
        server = await container("server").withNetworkAliases("fixture-peer")
            .withCommand(["/bin/sh", "-ec", start])
            .withWaitStrategy(Wait.forLogMessage("conjet-fixture-ready")).start();
        client = await container("client").withCommand(["/bin/sleep", "45"])
            .withWaitStrategy(Wait.forSuccessfulCommand("/bin/true")).start();
        const result = await client.exec(["/bin/sh", "-ec", check]);
        assert.equal(result.exitCode, 19, result.output);
        assert.equal(result.output, "conjet-sdk-canary\n");
    } finally {
        try {
            if (client) await client.stop({ timeout: 1000 });
        } finally {
            try {
                if (server) await server.stop({ timeout: 1000 });
            } finally {
                await network.stop();
            }
        }
    }
    console.log("fixture-complete");
}

run().catch((error) => {
    console.error(error);
    process.exitCode = 1;
});
