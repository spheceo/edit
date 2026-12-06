CREATE TABLE `_tables` (
	`name` text PRIMARY KEY NOT NULL,
	`number` integer NOT NULL,
	`raw` text
);
--> statement-breakpoint
CREATE TABLE `_kicks` (
	`machineId` text PRIMARY KEY NOT NULL,
	`action` text NOT NULL,
	`by` text NOT NULL,
	`at` real NOT NULL,
	`tries` integer NOT NULL,
	`lastError` text
);
