DROP TABLE `editLessons`;--> statement-breakpoint
-- The lessons inbox's entries in the change log go with it (Sphe, Dec 6: "remove"), so the way back's replay matches D1's tables.
DELETE FROM `_changes` WHERE `tbl` = 'editLessons';
