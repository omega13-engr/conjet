const dns = require("node:dns/promises");
const http = require("node:http");
const {setTimeout: wait} = require("node:timers/promises");

const [host, expected] = process.argv.slice(2);

function request(index) {
    return new Promise((resolve, reject) => {
        const response = http.get({
            host, port: 8080, path: "/echo?index=" + index, agent: false, timeout: 2000
        }, (reply) => {
            let text = "";
            reply.setEncoding("utf8");
            reply.on("data", (chunk) => { text += chunk; });
            reply.on("error", reject);
            reply.on("end", () => {
                if (reply.statusCode === 200 && text === "neutral-dns:" + index + "\n") {
                    resolve();
                } else {
                    reject(new Error("unexpected HTTP reply for index " + index));
                }
            });
        });
        response.on("error", reject);
        response.on("timeout", () => response.destroy(new Error("fixture HTTP deadline")));
    });
}

async function main() {
    for (let index = 0; index < 100; index++) {
        const addresses = await dns.lookup(host, {all: true});
        if (addresses.length !== 1 || addresses[0].address !== expected || addresses[0].family !== 4) {
            throw new Error("unexpected Node resolver result for " + host);
        }
        await request(index);
        await wait(20);
    }
    console.log("node=100;dns=verified");
}

main().catch((error) => { console.error(error); process.exitCode = 1; });
