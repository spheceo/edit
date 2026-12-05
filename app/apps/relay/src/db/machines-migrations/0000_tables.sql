CREATE TABLE `_changes` (
	`seq` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`at` real NOT NULL,
	`tbl` text NOT NULL,
	`rowId` text NOT NULL,
	`op` text NOT NULL,
	`row` text
);
--> statement-breakpoint
CREATE INDEX `_changes_by_row` ON `_changes` (`tbl`,`rowId`,`seq`);--> statement-breakpoint
CREATE TABLE `editMachines` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`machineId` text NOT NULL,
	`owner` text NOT NULL,
	`ownerName` text,
	`label` text NOT NULL,
	`name` text,
	`env` text NOT NULL,
	`build` text NOT NULL,
	`platform` text NOT NULL,
	`cores` real NOT NULL,
	`memoryBytes` real NOT NULL,
	`slots` real,
	`gpu` text,
	`encoders` text NOT NULL,
	`kind` text NOT NULL,
	`claude` integer NOT NULL,
	`supportDevice` text,
	`status` text NOT NULL,
	`lastSeen` real NOT NULL,
	`headroom` text,
	`speeds` text NOT NULL,
	`footage` text NOT NULL,
	`running` text NOT NULL,
	`kickedBy` text,
	`kickedAt` real
);
--> statement-breakpoint
CREATE INDEX `editMachines_by_machine` ON `editMachines` (`machineId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editMachines_by_owner` ON `editMachines` (`owner`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editSupportCommands` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`commandId` text NOT NULL,
	`deviceId` text NOT NULL,
	`owner` text NOT NULL,
	`operator` text NOT NULL,
	`kind` text NOT NULL,
	`projectId` text,
	`payload` text,
	`operatorName` text,
	`state` text NOT NULL,
	`createdAt` real NOT NULL,
	`expiresAt` real NOT NULL,
	`detail` text
);
--> statement-breakpoint
CREATE INDEX `editSupportCommands_by_device_state_expiry` ON `editSupportCommands` (`deviceId`,`state`,`expiresAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editSupportCommands_by_device` ON `editSupportCommands` (`deviceId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editSupportCommands_by_command` ON `editSupportCommands` (`commandId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editSupportDevices` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`deviceId` text NOT NULL,
	`owner` text NOT NULL,
	`label` text NOT NULL,
	`enabled` integer NOT NULL,
	`build` text NOT NULL,
	`updatedAt` real NOT NULL,
	`kicked` integer
);
--> statement-breakpoint
CREATE INDEX `editSupportDevices_by_device` ON `editSupportDevices` (`deviceId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editSupportDevices_by_owner` ON `editSupportDevices` (`owner`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editTaskLogs` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`taskId` text NOT NULL,
	`at` real NOT NULL,
	`machine` text NOT NULL,
	`line` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editTaskLogs_by_task` ON `editTaskLogs` (`taskId`,`at`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editTasks` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`taskId` text NOT NULL,
	`shortId` text NOT NULL,
	`owner` text NOT NULL,
	`ownerName` text,
	`kind` text NOT NULL,
	`projectId` text,
	`projectName` text,
	`what` text NOT NULL,
	`args` text NOT NULL,
	`parent` text,
	`chunkKey` text,
	`state` text NOT NULL,
	`machine` text,
	`pinned` text,
	`split` integer,
	`leaseUntil` real,
	`attempts` real NOT NULL,
	`tried` text NOT NULL,
	`build` text,
	`encoder` text,
	`needs` text NOT NULL,
	`estimates` text NOT NULL,
	`progress` real,
	`step` text,
	`why` text,
	`result` text,
	`error` text,
	`createdAt` real NOT NULL,
	`startedAt` real,
	`endedAt` real,
	`updatedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editTasks_by_task` ON `editTasks` (`taskId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_short` ON `editTasks` (`shortId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_owner_state` ON `editTasks` (`owner`,`state`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_machine_state` ON `editTasks` (`machine`,`state`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_parent` ON `editTasks` (`parent`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_project_state` ON `editTasks` (`projectId`,`state`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_state_lease` ON `editTasks` (`state`,`leaseUntil`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_owner_created` ON `editTasks` (`owner`,`createdAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_created` ON `editTasks` (`createdAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editTasks_by_ended` ON `editTasks` (`endedAt`,`_creationTime`);