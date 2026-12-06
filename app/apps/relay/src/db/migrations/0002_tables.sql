CREATE TABLE `_guard` (
	`ok` integer NOT NULL,
	CONSTRAINT "stale_read" CHECK("_guard"."ok" = 1)
);
