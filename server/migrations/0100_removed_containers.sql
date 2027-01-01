CREATE TABLE "removed_container" (
	"id" text PRIMARY KEY NOT NULL,
	"service_id" text NOT NULL,
	"deployment_id" text,
	"container_id" text NOT NULL,
	"name" text NOT NULL,
	"image" text NOT NULL,
	"exit_code" integer,
	"oom_killed" boolean DEFAULT false NOT NULL,
	"logs" text NOT NULL,
	"started_at" timestamp with time zone NOT NULL,
	"removed_at" timestamp with time zone DEFAULT now() NOT NULL,
	CONSTRAINT "removed_container_container_id_unique" UNIQUE("container_id")
);
--> statement-breakpoint
ALTER TABLE "removed_container" ADD CONSTRAINT "removed_container_service_id_service_id_fk" FOREIGN KEY ("service_id") REFERENCES "public"."service"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE INDEX "removed_container_service_idx" ON "removed_container" USING btree ("service_id","removed_at");--> statement-breakpoint
CREATE TRIGGER serve_removed_container_change AFTER INSERT ON removed_container FOR EACH ROW EXECUTE FUNCTION serve_notify_change();
