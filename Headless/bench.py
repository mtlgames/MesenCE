"""Run a command N times in parallel; report wall s, CPU s (whole process tree) and peak tree working set MB.
    python bench.py N -- cmd args...   ({i} in args is replaced by the run index)"""
import subprocess, sys, time
import psutil

n = int(sys.argv[1])
cmd = sys.argv[sys.argv.index("--") + 1:]
t0 = time.perf_counter()
procs = [psutil.Popen([c.replace("{i}", str(i)) for c in cmd], stdout=subprocess.DEVNULL) for i in range(n)]
cpu, peak = {}, 0
while any(p.poll() is None for p in procs):
    rss = 0
    for p in procs:
        try:
            tree = [p] + p.children(recursive=True)
        except psutil.Error:
            continue
        for q in tree:
            try:
                with q.oneshot():
                    t = q.cpu_times()
                    cpu[q.pid] = t.user + t.system
                    rss += q.memory_info().rss
            except psutil.Error:
                pass
    peak = max(peak, rss)
    time.sleep(0.05)
wall = time.perf_counter() - t0
codes = [p.returncode for p in procs]
print(f"runs={n} wall={wall:.2f}s cpu={sum(cpu.values()):.2f}s peak_rss={peak / 2**20:.0f}MB codes={codes}")
