// RUSAGE_INFO_V0, sys/resource.h. CPU is cumulative nanoseconds per PID.
// WebKit services parented by launchd cannot be attributed from this tree.
import { dlopen } from "bun:ffi";
const { proc_pid_rusage, mach_timebase_info } = dlopen("/usr/lib/libSystem.B.dylib", {
  proc_pid_rusage: { args: ["i32", "i32", "ptr"], returns: "i32" },
  mach_timebase_info: { args: ["ptr"], returns: "i32" },
}).symbols;
const timebase = new Uint32Array(2);
mach_timebase_info(timebase);

export function sample(roots: Map<number, string>, gpu: boolean) {
  const tree = Bun.spawnSync(["ps", "-axo", "pid=,ppid=,comm="]).stdout.toString().trim().split("\n")
    .map(line => line.trim().split(/\s+/, 3));
  const roles = new Map(roots);
  for (let before = -1; before !== roles.size;) {
    before = roles.size;
    for (const [pid, parent, command] of tree) {
      if (!roles.has(+pid) && roles.has(+parent)) roles.set(+pid, /ffmpeg/i.test(command) ? "ffmpeg" : "other");
    }
  }
  const processes = [];
  for (const [pid, role] of roles) {
    const info = new BigUint64Array(12);
    if (proc_pid_rusage(pid, 0, info) === 0)
      processes.push({ pid, role, cpuNs: Number(info[2] + info[3]) * timebase[0] / timebase[1], bytes: Number(info[9]) });
  }
  const percent = gpu && /"Device Utilization %"=(\d+)/.exec(Bun.spawnSync(["ioreg", "-r", "-c", "AGXAccelerator", "-d", "1"]).stdout.toString());
  return { processes, gpu: percent ? Number(percent[1]) : undefined };
}
