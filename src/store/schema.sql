CREATE TABLE photo (
	id INTEGER NOT NULL,
	filename VARCHAR(256) NOT NULL,
	portrait_version VARCHAR(256),
	landscape_version VARCHAR(256),
	thumbnail VARCHAR(256),
	uploaded_at DATETIME,
	heading TEXT,
	media_type VARCHAR(10),
	duration FLOAT,
	exif_metadata JSON,
	source VARCHAR(50),
	PRIMARY KEY (id)
);
CREATE TABLE playlist (
	id INTEGER NOT NULL,
	name VARCHAR(256) NOT NULL,
	created_at DATETIME,
	updated_at DATETIME,
	PRIMARY KEY (id),
	UNIQUE (name)
);
CREATE TABLE photo_frame (
	id VARCHAR(50) NOT NULL,
	name VARCHAR(100),
	"order" INTEGER,
	sleep_interval FLOAT,
	orientation VARCHAR(20),
	battery_level FLOAT,
	last_wake_time DATETIME,
	next_wake_time DATETIME,
	last_diagnostic DATETIME,
	current_photo_id INTEGER,
	shuffle_enabled BOOLEAN,
	snap_to_hour BOOLEAN,
	deep_sleep_enabled BOOLEAN,
	deep_sleep_start INTEGER,
	deep_sleep_end INTEGER,
	frame_type VARCHAR(20),
	contrast_factor FLOAT,
	saturation INTEGER,
	blue_adjustment INTEGER,
	padding INTEGER,
	color_map JSON,
	overshoot_guard_enabled BOOLEAN,
	manufacturer VARCHAR(256),
	model VARCHAR(256),
	hardware_rev VARCHAR(256),
	firmware_rev VARCHAR(256),
	screen_resolution VARCHAR(256),
	aspect_ratio VARCHAR(256),
	os VARCHAR(256),
	capabilities JSON,
	playlist_id INTEGER,
	diagnostics JSON,
	PRIMARY KEY (id),
	FOREIGN KEY(current_photo_id) REFERENCES photo (id),
	FOREIGN KEY(playlist_id) REFERENCES playlist (id)
);
CREATE TABLE playlist_entry (
	id INTEGER NOT NULL,
	photo_id INTEGER NOT NULL,
	"order" INTEGER NOT NULL,
	date_added DATETIME,
	playlist_id INTEGER,
	PRIMARY KEY (id),
	FOREIGN KEY(photo_id) REFERENCES photo (id),
	FOREIGN KEY(playlist_id) REFERENCES playlist (id)
);
CREATE TABLE plugin_instance (
	id INTEGER NOT NULL,
	plugin_id VARCHAR(100) NOT NULL,
	name VARCHAR(256) NOT NULL,
	config JSON NOT NULL,
	cron VARCHAR(100) NOT NULL,
	enabled BOOLEAN NOT NULL,
	photo_id INTEGER,
	created_at DATETIME,
	last_run_at DATETIME,
	last_run_ok BOOLEAN,
	last_error TEXT,
	PRIMARY KEY (id),
	UNIQUE (photo_id),
	FOREIGN KEY(photo_id) REFERENCES photo (id)
);
CREATE TABLE event_log (
	id INTEGER NOT NULL,
	frame_id VARCHAR(50) NOT NULL,
	event_type VARCHAR(50) NOT NULL,
	timestamp DATETIME,
	source VARCHAR(50) NOT NULL,
	details JSON,
	PRIMARY KEY (id),
	FOREIGN KEY(frame_id) REFERENCES photo_frame (id)
);
CREATE TABLE plugin_run_log (
	id INTEGER NOT NULL,
	instance_id INTEGER NOT NULL,
	ran_at DATETIME,
	success BOOLEAN NOT NULL,
	error TEXT,
	duration_ms INTEGER,
	PRIMARY KEY (id),
	FOREIGN KEY(instance_id) REFERENCES plugin_instance (id) ON DELETE CASCADE
);
