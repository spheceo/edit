import { defineConfig } from "drizzle-kit";

// The Machines Durable Object's tables (src/db/machines-schema.ts): its migrations run in the object itself.
export default defineConfig({ dialect: "sqlite", schema: "./src/db/machines-schema.ts", out: "./src/db/machines-migrations" });
