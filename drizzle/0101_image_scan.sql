CREATE TABLE "image_scan" (
	"id" text PRIMARY KEY NOT NULL,
	"service_id" text NOT NULL,
	"compose_service" text DEFAULT '' NOT NULL,
	"ref" text NOT NULL,
	"image_id" text NOT NULL,
	"scanned_at" timestamp with time zone,
	"tried_at" timestamp with time zone NOT NULL,
	"findings" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"counts" jsonb,
	"error" text
);
--> statement-breakpoint
ALTER TABLE "server" ADD COLUMN "image_scan" boolean DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE "image_scan" ADD CONSTRAINT "image_scan_service_id_service_id_fk" FOREIGN KEY ("service_id") REFERENCES "public"."service"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE UNIQUE INDEX "image_scan_service_idx" ON "image_scan" USING btree ("service_id","compose_service");--> statement-breakpoint
CREATE TRIGGER serve_image_scan_change AFTER INSERT OR UPDATE ON image_scan FOR EACH ROW EXECUTE FUNCTION serve_notify_change();
