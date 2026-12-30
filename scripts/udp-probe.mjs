// Diagnoses the path WebRTC media takes: measures gaps in a UDP flow between two sockets of
// this host, bound to given interface addresses. A call whose video freezes while the network
// log shows the peer still sending points at the path; this shows whether UDP on that address
// is delivered steadily.
//
// Usage: node scripts/udp-probe.mjs <sender address> [<receiver address>] [<seconds>]
// Try the address the call used (the `local candidate` lines in the call log), and for
// comparison the address of another interface such as Wi-Fi.
//
// Each packet carries its send time and a sequence number, so a slow sender can be told apart
// from a slow path: a sender stall shows up as an arrival gap with a normal delay, a path
// blackout as a spike in delay or as lost packets.
import dgram from 'node:dgram';

const [senderAddress, receiverAddress = senderAddress] = process.argv.slice(2);
const seconds = Number(process.argv[4] ?? 30);
const BATCH = 10; // packets per 50 ms => 200 packets per second, like audio + video + RTCP

const receiver = dgram.createSocket('udp4');
const sender = dgram.createSocket('udp4');

let sent = 0;
let sendErrors = 0;
let received = 0;
let lost = 0;
let maxDelayMs = 0;
let maxArrivalGapMs = 0;
let previousArrival = 0;
let previousSeq = -1;
const blackouts = [];

receiver.on('message', (buffer) => {
    received++;
    const [seq, sentAt] = buffer.toString().split(',').map(Number);
    const now = performance.now();
    const delay = now - sentAt;
    maxDelayMs = Math.max(maxDelayMs, delay);
    if (previousSeq >= 0 && seq > previousSeq + 1) lost += seq - previousSeq - 1;
    previousSeq = seq;
    if (previousArrival > 0) {
        const gap = now - previousArrival;
        if (gap > 500) blackouts.push(Math.round(gap));
        maxArrivalGapMs = Math.max(maxArrivalGapMs, gap);
    }
    previousArrival = now;
});

receiver.on('error', (error) => finish(`receiver error: ${error.message}`));
sender.on('error', (error) => finish(`sender error: ${error.message}`));

let timer;

function finish(note) {
    clearInterval(timer);
    console.log(JSON.stringify({
        senderAddress,
        receiverAddress,
        seconds,
        sent,
        received,
        lost,
        maxDelayMs: Math.round(maxDelayMs),
        maxArrivalGapMs: Math.round(maxArrivalGapMs),
        arrivalGapsOver500ms: blackouts,
        sendErrors,
        note,
    }));
    sender.close();
    receiver.close();
}

receiver.bind(0, receiverAddress, () => {
    const port = receiver.address().port;
    sender.bind(0, senderAddress, () => {
        const startedAt = performance.now();
        timer = setInterval(() => {
            for (let i = 0; i < BATCH; i++) {
                sender.send(`${sent++},${Math.round(performance.now())}`, port, receiverAddress, (error) => {
                    if (error) sendErrors++;
                });
            }
            if (performance.now() - startedAt > seconds * 1000) {
                clearInterval(timer);
                setTimeout(() => finish('done'), 1000);
            }
        }, 50);
    });
});
