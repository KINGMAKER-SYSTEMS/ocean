import json, subprocess, sys, time, statistics
B = sys.argv[1]
def run(delay):
    p = subprocess.Popen([B + "/deskd"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
    out = []
    def call(i, m, params):
        t = time.time()
        p.stdin.write((json.dumps({"id": i, "method": m, "params": params}) + "\n").encode())
        while True:
            msg = json.loads(p.stdout.readline())
            if msg.get("id") == i:
                return (time.time() - t) * 1000, msg
    call(0, "hello", {})
    time.sleep(delay)
    first = call(1, "capture", {"max_width": 1280, "quality": 0.7})[0]
    warm = [call(2 + k, "capture", {"max_width": 1280, "quality": 0.7})[0] for k in range(5)]
    full = [call(10 + k, "capture", {"quality": 0.7})[0] for k in range(5)]
    p.stdin.close(); p.wait(5)
    return first, statistics.median(warm), statistics.median(full)
cold = [run(0) for _ in range(5)]
pre = [run(1.0) for _ in range(5)]
print("first capture right after hello (prewarm racing):", [round(c[0], 1) for c in cold], "median", round(statistics.median(c[0] for c in cold), 1))
print("first capture 1 s after start (prewarmed):", [round(c[0], 1) for c in pre], "median", round(statistics.median(c[0] for c in pre), 1))
print("warm 1280 median of medians:", round(statistics.median(c[1] for c in cold + pre), 1), " warm full:", round(statistics.median(c[2] for c in cold + pre), 1))
