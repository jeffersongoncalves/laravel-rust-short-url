use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("short_url_urls", |table| {
            table.id();
            table.string("uuid").unique();
            table.big_integer("user_id").nullable().index();
            table.string("url_key").length(64).unique();
            table.text("destination_url");
            table.string("title").nullable();
            table.text("notes").nullable();
            table.boolean("is_enabled").default(true);
            table.integer("redirect_status_code").default(302);
            table.boolean("single_use").default(false);
            table.boolean("forward_query_params").default(true);
            table.boolean("strip_utm_from_destination").default(false);
            table.big_integer("max_visits").nullable();
            table.big_integer("total_visits").default(0);
            table.big_integer("unique_visits").default(0);
            table.big_integer("bot_visits").default(0);
            table.timestamp("expires_at").nullable();
            table.timestamp("deactivated_at").nullable();
            table.string("expiration_redirect_url").length(2048).nullable();
            table.string("utm_source").nullable();
            table.string("utm_medium").nullable();
            table.string("utm_campaign").nullable();
            table.string("utm_term").nullable();
            table.string("utm_content").nullable();
            table.boolean("track_visits").default(true);
            table.boolean("track_ip_address").default(true);
            table.timestamp("last_visited_at").nullable();
            table.timestamp("archived_at").nullable();
            table.timestamp("created_at");
            table.timestamp("updated_at");
        })
        .await?;
    tx.schema()
        .create("short_url_visits", |table| {
            table.id();
            table
                .foreign_id("short_url_id")
                .references("short_url_urls")
                .cascade_on_delete();
            table.timestamp("visited_at");
            table.string("ip_hash").length(64).nullable();
            table.string("ip_anonymized").length(45).nullable();
            table.string("device_type").length(20).nullable();
            table.string("browser").nullable();
            table.string("browser_version").nullable();
            table.string("operating_system").nullable();
            table.string("operating_system_version").nullable();
            table.string("country").nullable();
            table.string("country_code").length(2).nullable();
            table.string("region").nullable();
            table.string("city").nullable();
            table.string("timezone").nullable();
            table.string("referer_url").length(2048).nullable();
            table.string("referer_host").nullable();
            table.string("referer_type").length(20).nullable();
            table.string("browser_language").length(20).nullable();
            table.string("utm_source").nullable();
            table.string("utm_medium").nullable();
            table.string("utm_campaign").nullable();
            table.string("utm_term").nullable();
            table.string("utm_content").nullable();
            table.boolean("is_bot").default(false);
            table.boolean("is_unique").default(false);
            table.timestamp("created_at");
            table.timestamp("updated_at");
            table.index(["short_url_id", "visited_at"]);
            table.index(["short_url_id", "ip_hash"]);
        })
        .await
}
