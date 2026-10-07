-- Artifact quotas and segmentation have one database source; no file import.
ALTER TABLE instance_settings ADD COLUMN artifact_single_file_limit INTEGER NOT NULL DEFAULT 10737418240
    CHECK (artifact_single_file_limit BETWEEN 1 AND 5497558138880);
ALTER TABLE instance_settings ADD COLUMN artifact_task_limit INTEGER NOT NULL DEFAULT 21474836480
    CHECK (artifact_task_limit BETWEEN 1 AND 9007199254740991 AND artifact_task_limit >= artifact_single_file_limit);
ALTER TABLE instance_settings ADD COLUMN artifact_multipart_threshold INTEGER NOT NULL DEFAULT 104857600
    CHECK (artifact_multipart_threshold BETWEEN 1 AND 5368709120);
ALTER TABLE instance_settings ADD COLUMN artifact_multipart_part_size INTEGER NOT NULL DEFAULT 67108864
    CHECK (artifact_multipart_part_size BETWEEN 5242880 AND 5368709120);
ALTER TABLE instance_settings ADD COLUMN artifact_copy_object_limit INTEGER NOT NULL DEFAULT 5368709120
    CHECK (artifact_copy_object_limit BETWEEN 1 AND 5368709120);
ALTER TABLE instance_settings ADD COLUMN artifact_copy_part_size INTEGER NOT NULL DEFAULT 536870912
    CHECK (artifact_copy_part_size BETWEEN 5242880 AND 5368709120);
