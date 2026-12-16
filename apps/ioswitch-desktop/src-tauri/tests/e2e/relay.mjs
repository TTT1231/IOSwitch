// 只转发到本次测试选定的中转。测试进程关闭 stdin 或退出时释放所有套接字。
import { createConnection, createServer } from "node:net";
import { createInterface } from "node:readline";

const sockets = new Set();
let enabled = true;
let refused = 0;
const input = createInterface({ input: process.stdin });
const lines = input[Symbol.asyncIterator]();
const { host, port } = JSON.parse((await lines.next()).value);

const server = createServer(client => {
    if (!enabled) {
        refused += 1;
        client.destroy();
        return;
    }
    const remote = createConnection({ host, port, family: 4 });
    const close = () => {
        client.destroy();
        remote.destroy();
        sockets.delete(client);
    };
    sockets.add(client);
    client.on("error", close).on("close", close);
    remote.on("error", close).on("close", close);
    client.pipe(remote).pipe(client);
});
server.listen(0, "127.0.0.1", () => console.log(server.address().port));
for await (const command of lines) {
    enabled = command === "resume";
    if (!enabled) {
        for (const socket of sockets) socket.destroy();
    }
    console.log(refused);
}
server.close();
for (const socket of sockets) socket.destroy();
