import { expect, test } from "bun:test";
import { buildRouter } from "../src/routes.ts";
import { respond } from "../src/http/server.ts";
import { fixtureHome, write } from "./helpers/home.ts";
import { media } from "./helpers/model.ts";

test("a project clean returns its key before detection ends and keeps the outcome for --wait", async () => {
  const f = fixtureHome("clean-job");
  let finish!: () => void;
  const gate = new Promise<void>((done) => { finish = done; });
  f.native.cleanDetect = async () => {
    await gate;
    return { detections: [], width: 64, height: 36, fps: 30, duration: 1 };
  };
  try {
    const id = f.store.create("Cleaning", { width: 64, height: 36, fps: 30 }).project.id;
    const path = f.dir + "/source.mp4";
    write(path, "");
    await f.store.update(id, "test", (project) => project.media.push(media({ id: "m", name: "source", path, kind: "video", duration: 1 })));
    const router = buildRouter();
    const call = async (route: string, start = false) => {
      const req = new Request(`http://localhost:7700/api/projects/${id}/clean/${route}`, start ? {
        method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ media: "m", keep: ["logo1"] }),
      } : {});
      req.headers.set("host", "localhost:7700");
      return (await respond(f.app, router, req, null))!;
    };
    const started = await (await call("start", true)).json() as { ticket: string };
    expect(started).toMatchObject({ key: "clean:" + id, options: [{ media: "m", options: { keep: ["logo1"] } }] });
    expect(await (await call("status")).json()).toMatchObject({ state: "running", args: { ticket: started.ticket } });
    finish();
    for (let n = 0; n < 100; n++) {
      const job = await (await call("status")).json() as { state: string; args: { items: unknown[] } };
      if (job.state === "done") { expect(job.args.items).toEqual([]); return; }
      await Bun.sleep(5);
    }
    throw new Error("clean did not finish");
  } finally {
    finish();
    f.cleanup();
  }
});
