CREATE TABLE `_storage` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`sha256` text NOT NULL,
	`size` integer NOT NULL,
	`contentType` text,
	`internalId` text NOT NULL,
	`key` text NOT NULL,
	`uploadedBy` text,
	`projectId` text,
	`attachedAt` real
);
--> statement-breakpoint
CREATE INDEX `_storage_by_key` ON `_storage` (`key`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `_storage_by_project` ON `_storage` (`projectId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountApps` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`app` text NOT NULL,
	`name` text NOT NULL,
	`manifest` text NOT NULL,
	`source` text NOT NULL,
	`fetchedAt` real NOT NULL,
	`triedAt` real NOT NULL,
	`lastError` text,
	`migratedAt` real
);
--> statement-breakpoint
CREATE INDEX `accountApps_by_app` ON `accountApps` (`app`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountAudit` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`at` real NOT NULL,
	`by` text,
	`byEmail` text,
	`action` text NOT NULL,
	`personId` text,
	`email` text,
	`detail` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountAudit_by_at` ON `accountAudit` (`at`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountAudit_by_person` ON `accountAudit` (`personId`,`at`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountCodes` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`hash` text NOT NULL,
	`personId` text NOT NULL,
	`app` text NOT NULL,
	`redirectUri` text NOT NULL,
	`challenge` text NOT NULL,
	`expiresAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountCodes_by_hash` ON `accountCodes` (`hash`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountCodes_by_expiresAt` ON `accountCodes` (`expiresAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountDevices` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`deviceHash` text NOT NULL,
	`userCode` text NOT NULL,
	`app` text NOT NULL,
	`label` text,
	`status` text NOT NULL,
	`personId` text,
	`interval` real NOT NULL,
	`lastPolledAt` real,
	`createdAt` real NOT NULL,
	`expiresAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountDevices_by_deviceHash` ON `accountDevices` (`deviceHash`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountDevices_by_userCode` ON `accountDevices` (`userCode`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountDevices_by_expiresAt` ON `accountDevices` (`expiresAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountFixer` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`machine` text NOT NULL,
	`name` text NOT NULL,
	`setBy` text NOT NULL,
	`setAt` real NOT NULL
);
--> statement-breakpoint
CREATE TABLE `accountKicked` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`machine` text NOT NULL,
	`app` text NOT NULL,
	`by` text NOT NULL,
	`at` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountKicked_by_machine` ON `accountKicked` (`machine`,`app`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountMachines` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`machine` text NOT NULL,
	`app` text NOT NULL,
	`name` text NOT NULL,
	`email` text,
	`working` text NOT NULL,
	`busy` integer,
	`firstSeenAt` real NOT NULL,
	`lastSeenAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountMachines_by_machine` ON `accountMachines` (`machine`,`app`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountMachines_by_lastSeenAt` ON `accountMachines` (`lastSeenAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountPeople` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`email` text NOT NULL,
	`emailKey` text NOT NULL,
	`name` text,
	`image` text,
	`googleSub` text,
	`perms` text NOT NULL,
	`epoch` real NOT NULL,
	`addedAt` real NOT NULL,
	`addedBy` text,
	`lastSignInAt` real,
	`apps` text NOT NULL,
	`deviceMisses` text
);
--> statement-breakpoint
CREATE INDEX `accountPeople_by_emailKey` ON `accountPeople` (`emailKey`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountPeople_by_addedAt` ON `accountPeople` (`addedAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountPermissions` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`app` text NOT NULL,
	`feature` text NOT NULL,
	`label` text NOT NULL,
	`addedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountPermissions_by_app` ON `accountPermissions` (`app`,`feature`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountRequests` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`email` text NOT NULL,
	`emailKey` text NOT NULL,
	`name` text,
	`image` text,
	`firstAt` real NOT NULL,
	`lastAt` real NOT NULL,
	`tries` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `accountRequests_by_emailKey` ON `accountRequests` (`emailKey`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountRequests_by_lastAt` ON `accountRequests` (`lastAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `accountSessions` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`secretHash` text NOT NULL,
	`previousHash` text,
	`rotatedAt` real,
	`personId` text NOT NULL,
	`app` text NOT NULL,
	`label` text,
	`createdAt` real NOT NULL,
	`lastUsedAt` real NOT NULL,
	`expiresAt` real NOT NULL,
	`refreshes` real NOT NULL,
	`machine` text
);
--> statement-breakpoint
CREATE INDEX `accountSessions_by_key` ON `accountSessions` (`key`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountSessions_by_person` ON `accountSessions` (`personId`,`app`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountSessions_by_expiresAt` ON `accountSessions` (`expiresAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `accountSessions_by_machine` ON `accountSessions` (`machine`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `channelGroups` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`lanes` text,
	`archived` integer,
	`at` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `channelGroups_by_key` ON `channelGroups` (`key`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `channels` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`youtubeId` text,
	`handle` text,
	`title` text NOT NULL,
	`description` text NOT NULL,
	`avatar` text,
	`banner` text,
	`uploads` text,
	`subscribers` real,
	`videos` real,
	`views` real,
	`country` text,
	`publishedAt` text,
	`label` text,
	`fetchedAt` real NOT NULL,
	`narration` text,
	`style` text,
	`compilation` integer,
	`watermark` text,
	`watermarkUpload` text,
	`watermarkLook` text,
	`trello` text,
	`competitors` text,
	`lanes` text,
	`archived` integer,
	`group` text,
	`addedBy` text NOT NULL,
	`at` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `channels_by_key` ON `channels` (`key`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `channels_by_youtube` ON `channels` (`youtubeId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `cleanup` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`kind` text NOT NULL,
	`target` text NOT NULL,
	`attempts` real NOT NULL,
	`lastError` text,
	`nextAt` real NOT NULL,
	`createdAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `cleanup_by_target` ON `cleanup` (`kind`,`target`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `cleanup_by_nextAt` ON `cleanup` (`nextAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editLater` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`until` real,
	`done` integer,
	`at` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editLater_by_key` ON `editLater` (`key`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editLessons` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`lesson` text NOT NULL,
	`quote` text NOT NULL,
	`from` text,
	`part` text NOT NULL,
	`style` text,
	`scope` text NOT NULL,
	`source` text,
	`status` text NOT NULL,
	`outcome` text,
	`at` real NOT NULL,
	`by` text NOT NULL,
	`closedAt` real,
	`closedBy` text
);
--> statement-breakpoint
CREATE INDEX `editLessons_by_status` ON `editLessons` (`status`,`at`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editLibrary` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`kind` text NOT NULL,
	`projectId` text,
	`name` text NOT NULL,
	`current` real NOT NULL,
	`latest` real NOT NULL,
	`note` text,
	`brief` text,
	`category` text,
	`archived` integer,
	`niches` text,
	`project` text,
	`at` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editLibrary_by_key` ON `editLibrary` (`key`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editLibrary_by_kind` ON `editLibrary` (`kind`,`name`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editLibrary_by_project` ON `editLibrary` (`projectId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editLibraryVersions` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`key` text NOT NULL,
	`n` real NOT NULL,
	`files` text,
	`text` text,
	`reason` text,
	`from` text,
	`source` text,
	`project` text,
	`at` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editLibraryVersions_by_key_n` ON `editLibraryVersions` (`key`,`n`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editLocks` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`projectId` text NOT NULL,
	`holder` text NOT NULL,
	`token` text NOT NULL,
	`until` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editLocks_by_project` ON `editLocks` (`projectId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editMedia` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`source` text NOT NULL,
	`name` text NOT NULL,
	`originalKey` text NOT NULL,
	`originalReady` integer NOT NULL,
	`proxyKey` text,
	`proxyReady` integer NOT NULL,
	`size` real NOT NULL,
	`duration` real,
	`createdAt` real NOT NULL,
	`updatedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editMedia_by_source` ON `editMedia` (`source`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editNotes` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`projectId` text NOT NULL,
	`text` text NOT NULL,
	`frame` real NOT NULL,
	`endFrame` real,
	`fps` real NOT NULL,
	`clipId` text,
	`source` text,
	`sourceMs` real,
	`box` text,
	`status` text NOT NULL,
	`fix` text,
	`reason` text,
	`at` real NOT NULL,
	`updatedAt` real NOT NULL,
	`by` text NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editNotes_by_project` ON `editNotes` (`projectId`,`at`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editProjects` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`projectId` text NOT NULL,
	`name` text NOT NULL,
	`rev` real NOT NULL,
	`body` text NOT NULL,
	`bodySize` real NOT NULL,
	`updatedAt` real NOT NULL,
	`updatedBy` text NOT NULL,
	`summary` text NOT NULL,
	`archived` text,
	`restore` text,
	`createdBy` text,
	`openedAt` real,
	`footageCleared` text
);
--> statement-breakpoint
CREATE INDEX `editProjects_by_project` ON `editProjects` (`projectId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editProjects_by_updated` ON `editProjects` (`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editProjects_by_body` ON `editProjects` (`body`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `editSeen` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`sub` text NOT NULL,
	`key` text NOT NULL,
	`at` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `editSeen_by_sub_key` ON `editSeen` (`sub`,`key`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `editSeen_by_sub_at` ON `editSeen` (`sub`,`at`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `ideas` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`ideaId` text NOT NULL,
	`workspace` text NOT NULL,
	`rev` real NOT NULL,
	`body` text NOT NULL,
	`summary` text NOT NULL,
	`updatedAt` real NOT NULL,
	`updatedBy` text NOT NULL,
	`deletedAt` real,
	`createdBy` text
);
--> statement-breakpoint
CREATE INDEX `ideas_by_idea` ON `ideas` (`ideaId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `ideas_by_updated` ON `ideas` (`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `projectSizes` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`app` text NOT NULL,
	`projectId` text NOT NULL,
	`bytes` real NOT NULL,
	`frees` real NOT NULL,
	`computedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `projectSizes_by_project` ON `projectSizes` (`app`,`projectId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `reviewNotes` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`reviewId` text NOT NULL,
	`app` text NOT NULL,
	`sourceId` text NOT NULL,
	`version` real NOT NULL,
	`parentId` text,
	`anchor` text,
	`text` text NOT NULL,
	`author` text NOT NULL,
	`guest` text,
	`person` text,
	`image` text,
	`fromApp` integer NOT NULL,
	`status` text NOT NULL,
	`doneInVersion` real,
	`changedRanges` text,
	`fixSummary` text,
	`attempt` text,
	`deletedAt` real,
	`intent` text,
	`scope` text,
	`box` text,
	`suggestion` text,
	`replacement` text,
	`outcome` text,
	`context` text,
	`group` text,
	`action` text,
	`general` integer,
	`pin` text,
	`confirmed` text,
	`notFixed` text,
	`statusReport` text,
	`statusHistory` text,
	`seq` real NOT NULL,
	`createdAt` real NOT NULL,
	`updatedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `reviewNotes_by_review` ON `reviewNotes` (`reviewId`,`createdAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_app_seq` ON `reviewNotes` (`app`,`seq`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_app_updated` ON `reviewNotes` (`app`,`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_guest` ON `reviewNotes` (`guest`,`createdAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_person` ON `reviewNotes` (`person`,`createdAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `reviewSeq` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`app` text NOT NULL,
	`seq` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `reviewSeq_by_app` ON `reviewSeq` (`app`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `reviewVersions` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`reviewId` text NOT NULL,
	`n` real NOT NULL,
	`kind` text NOT NULL,
	`key` text NOT NULL,
	`posterKey` text,
	`sourceRev` real,
	`meta` text NOT NULL,
	`createdBy` text NOT NULL,
	`createdAt` real NOT NULL,
	`deletedAt` real,
	`sizeBytes` real
);
--> statement-breakpoint
CREATE INDEX `reviewVersions_by_review` ON `reviewVersions` (`reviewId`,`n`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `reviews` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`app` text NOT NULL,
	`sourceId` text NOT NULL,
	`title` text NOT NULL,
	`token` text NOT NULL,
	`access` text NOT NULL,
	`currentVersion` real NOT NULL,
	`approved` text,
	`openCount` real NOT NULL,
	`noteCount` real NOT NULL,
	`createdBy` text NOT NULL,
	`createdAt` real NOT NULL,
	`updatedAt` real NOT NULL,
	`fix` text
);
--> statement-breakpoint
CREATE INDEX `reviews_by_token` ON `reviews` (`token`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviews_by_source` ON `reviews` (`app`,`sourceId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviews_by_app_updated` ON `reviews` (`app`,`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `reviews_by_updated` ON `reviews` (`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `thumbnailAssets` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`assetId` text NOT NULL,
	`body` text NOT NULL,
	`updatedAt` real NOT NULL,
	`updatedBy` text NOT NULL,
	`deletedAt` real
);
--> statement-breakpoint
CREATE INDEX `thumbnailAssets_by_asset` ON `thumbnailAssets` (`assetId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `thumbnails` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`thumbId` text NOT NULL,
	`workspace` text,
	`rev` real NOT NULL,
	`body` text NOT NULL,
	`summary` text NOT NULL,
	`updatedAt` real NOT NULL,
	`updatedBy` text NOT NULL,
	`deletedAt` real,
	`createdBy` text
);
--> statement-breakpoint
CREATE INDEX `thumbnails_by_thumb` ON `thumbnails` (`thumbId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `thumbnails_by_updated` ON `thumbnails` (`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `writerScripts` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`scriptId` text NOT NULL,
	`title` text NOT NULL,
	`rev` real NOT NULL,
	`bodyKey` text NOT NULL,
	`bodySize` real NOT NULL,
	`files` text NOT NULL,
	`summary` text NOT NULL,
	`updatedAt` real NOT NULL,
	`updatedBy` text NOT NULL,
	`deletedAt` real,
	`handoff` text,
	`archived` text,
	`restore` text,
	`createdBy` text,
	`changedAt` real
);
--> statement-breakpoint
CREATE INDEX `writerScripts_by_script` ON `writerScripts` (`scriptId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `writerScripts_by_updated` ON `writerScripts` (`updatedAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `writerScripts_by_changed` ON `writerScripts` (`changedAt`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `writerSupportCommands` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`commandId` text NOT NULL,
	`deviceId` text NOT NULL,
	`owner` text NOT NULL,
	`operator` text NOT NULL,
	`kind` text NOT NULL,
	`scriptId` text,
	`state` text NOT NULL,
	`createdAt` real NOT NULL,
	`expiresAt` real NOT NULL,
	`detail` text
);
--> statement-breakpoint
CREATE INDEX `writerSupportCommands_by_device_state_expiry` ON `writerSupportCommands` (`deviceId`,`state`,`expiresAt`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `writerSupportCommands_by_device` ON `writerSupportCommands` (`deviceId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `writerSupportCommands_by_command` ON `writerSupportCommands` (`commandId`,`_creationTime`);--> statement-breakpoint
CREATE TABLE `writerSupportDevices` (
	`_id` text PRIMARY KEY NOT NULL,
	`_creationTime` real NOT NULL,
	`deviceId` text NOT NULL,
	`owner` text NOT NULL,
	`label` text NOT NULL,
	`build` text NOT NULL,
	`updatedAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `writerSupportDevices_by_device` ON `writerSupportDevices` (`deviceId`,`_creationTime`);--> statement-breakpoint
CREATE INDEX `writerSupportDevices_by_owner` ON `writerSupportDevices` (`owner`,`_creationTime`);--> statement-breakpoint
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
CREATE TABLE `_tables` (
	`name` text PRIMARY KEY NOT NULL,
	`number` integer NOT NULL,
	`raw` text
);
--> statement-breakpoint
CREATE TABLE `_uploads` (
	`storageId` text PRIMARY KEY NOT NULL,
	`secretHash` text NOT NULL,
	`by` text NOT NULL,
	`createdAt` real NOT NULL,
	`expiresAt` real NOT NULL
);
--> statement-breakpoint
CREATE INDEX `_uploads_by_expiry` ON `_uploads` (`expiresAt`);