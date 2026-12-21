-- Last run of schedules that do not belong to a repository (maintenance,
-- pool verification). schedule_state cannot hold them: its key references
-- repository(id).
CREATE TABLE system_schedule (
    name       TEXT PRIMARY KEY,
    last_fired INTEGER NOT NULL
);
