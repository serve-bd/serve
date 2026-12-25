CREATE TABLE "ai_picture" (
	"id" text PRIMARY KEY NOT NULL,
	"chat_id" text NOT NULL,
	"data" text NOT NULL,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "ai_picture" ADD CONSTRAINT "ai_picture_chat_id_ai_chat_id_fk" FOREIGN KEY ("chat_id") REFERENCES "public"."ai_chat"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
CREATE INDEX "ai_picture_chat_idx" ON "ai_picture" USING btree ("chat_id");