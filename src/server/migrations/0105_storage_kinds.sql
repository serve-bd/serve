ALTER TABLE "s3_destination" ADD COLUMN "kind" text DEFAULT 's3' NOT NULL;--> statement-breakpoint
ALTER TABLE "s3_destination" ADD COLUMN "host_key" text;