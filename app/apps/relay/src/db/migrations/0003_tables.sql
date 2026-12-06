DROP INDEX `accountApps_by_app`;--> statement-breakpoint
CREATE INDEX `accountApps_by_app` ON `accountApps` (`app`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountAudit_by_at`;--> statement-breakpoint
DROP INDEX `accountAudit_by_person`;--> statement-breakpoint
CREATE INDEX `accountAudit_by_at` ON `accountAudit` (`at`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `accountAudit_by_person` ON `accountAudit` (`personId`,`at`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountCodes_by_expiresAt`;--> statement-breakpoint
CREATE INDEX `accountCodes_by_expiresAt` ON `accountCodes` (`expiresAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountDevices_by_expiresAt`;--> statement-breakpoint
CREATE INDEX `accountDevices_by_expiresAt` ON `accountDevices` (`expiresAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountMachines_by_lastSeenAt`;--> statement-breakpoint
CREATE INDEX `accountMachines_by_lastSeenAt` ON `accountMachines` (`lastSeenAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountPeople_by_addedAt`;--> statement-breakpoint
CREATE INDEX `accountPeople_by_addedAt` ON `accountPeople` (`addedAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountPermissions_by_app`;--> statement-breakpoint
CREATE INDEX `accountPermissions_by_app` ON `accountPermissions` (`app`,`feature`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountRequests_by_lastAt`;--> statement-breakpoint
CREATE INDEX `accountRequests_by_lastAt` ON `accountRequests` (`lastAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `accountSessions_by_person`;--> statement-breakpoint
DROP INDEX `accountSessions_by_expiresAt`;--> statement-breakpoint
DROP INDEX `accountSessions_by_machine`;--> statement-breakpoint
CREATE INDEX `accountSessions_by_person` ON `accountSessions` (`personId`,`app`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `accountSessions_by_expiresAt` ON `accountSessions` (`expiresAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `accountSessions_by_machine` ON `accountSessions` (`machine`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `editProjects_by_updated`;--> statement-breakpoint
CREATE INDEX `editProjects_by_updated` ON `editProjects` (`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `ideas_by_updated`;--> statement-breakpoint
CREATE INDEX `ideas_by_updated` ON `ideas` (`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `reviewNotes_by_review`;--> statement-breakpoint
DROP INDEX `reviewNotes_by_app_seq`;--> statement-breakpoint
DROP INDEX `reviewNotes_by_app_updated`;--> statement-breakpoint
DROP INDEX `reviewNotes_by_guest`;--> statement-breakpoint
DROP INDEX `reviewNotes_by_person`;--> statement-breakpoint
CREATE INDEX `reviewNotes_by_review` ON `reviewNotes` (`reviewId`,`createdAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_app_seq` ON `reviewNotes` (`app`,`seq`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_app_updated` ON `reviewNotes` (`app`,`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_guest` ON `reviewNotes` (`guest`,`createdAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `reviewNotes_by_person` ON `reviewNotes` (`person`,`createdAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `reviewVersions_by_review`;--> statement-breakpoint
CREATE INDEX `reviewVersions_by_review` ON `reviewVersions` (`reviewId`,`n`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `reviews_by_app_updated`;--> statement-breakpoint
DROP INDEX `reviews_by_updated`;--> statement-breakpoint
CREATE INDEX `reviews_by_app_updated` ON `reviews` (`app`,`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `reviews_by_updated` ON `reviews` (`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `thumbnails_by_updated`;--> statement-breakpoint
CREATE INDEX `thumbnails_by_updated` ON `thumbnails` (`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
DROP INDEX `writerScripts_by_updated`;--> statement-breakpoint
DROP INDEX `writerScripts_by_changed`;--> statement-breakpoint
CREATE INDEX `writerScripts_by_updated` ON `writerScripts` (`updatedAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `writerScripts_by_changed` ON `writerScripts` (`changedAt`,`_creationTime`,`_id`);--> statement-breakpoint
CREATE INDEX `editLater_by_creation` ON `editLater` (`_creationTime`);