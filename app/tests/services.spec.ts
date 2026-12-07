import { test, expect, openApp } from "./fixtures";

/* Mock mode: the Services screen with the newer engines (ClickHouse, CockroachDB, SurrealDB, Elasticsearch,
 * RabbitMQ, NATS, KeyDB, InfluxDB). Everything here is the mock's data, not a real daemon. */

test.describe("services: newer engines", () => {
  test("a broker and an analytics database are listed under their own sections", async ({ page }) => {
    await openApp(page, "services");
    const view = page.locator("main .view");
    await expect(view).toContainText("Message brokers");
    await expect(view).toContainText("RabbitMQ");
    await expect(view).toContainText("port 5672");
    await expect(view).toContainText("ClickHouse");
    await expect(view).toContainText("port 8123");
    // The broker is stopped in the mock; ClickHouse is running.
    await expect(page.locator("main .view").getByText("RabbitMQ latest").first()).toBeVisible();
  });

  test("Add a service offers every new engine", async ({ page }) => {
    await openApp(page, "services");
    await page.getByRole("button", { name: "Add a service" }).first().click();
    const dlg = page.locator("dialog[aria-label='Add a service']");
    await expect(dlg).toBeVisible();
    for (const name of ["ClickHouse", "CockroachDB", "SurrealDB", "Elasticsearch", "RabbitMQ", "NATS", "KeyDB", "InfluxDB"]) {
      await expect(dlg.getByText(name, { exact: true }).first(), name).toBeVisible();
    }
    // Brokers are their own kind in the picker.
    await expect(dlg.getByText("Messaging").first()).toBeVisible();
    await dlg.getByText("NATS", { exact: true }).first().click();
    await expect(page.locator("dialog[aria-label='Add NATS instance']")).toBeVisible();
  });

  test("a running ClickHouse offers its web console; a broker says it is connect-only", async ({ page }) => {
    await openApp(page, "services");
    await page.locator("main .view").getByText("clickhouse", { exact: true }).first().click();
    const dlg = page.locator("dialog[aria-label='clickhouse']");
    await expect(dlg).toBeVisible();
    await expect(dlg.getByText("Open the web console")).toBeVisible();
    await expect(dlg.getByText("http://127.0.0.1:8123/play")).toBeVisible();
    await dlg.getByRole("button", { name: "Close" }).click();

    await page.locator("main .view").getByText("rabbitmq", { exact: true }).first().click();
    const mq = page.locator("dialog[aria-label='rabbitmq']");
    await expect(mq).toBeVisible();
    await expect(mq.getByText("can't browse its data")).toBeVisible();
  });
});

test.describe("services: data and app stack engines", () => {
  test("Add a service offers them", async ({ page }) => {
    await openApp(page, "services");
    await page.getByRole("button", { name: "Add a service" }).first().click();
    const dlg = page.locator("dialog[aria-label='Add a service']");
    for (const name of ["Qdrant", "Ollama", "Kafka", "Temporal", "Centrifugo", "Keycloak", "Neo4j"]) {
      await expect(dlg.getByText(name, { exact: true }).first(), name).toBeVisible();
    }
  });

  test("Keycloak offers its console and generated password", async ({ page }) => {
    await openApp(page, "services");
    await page.locator("main .view").getByText("keycloak", { exact: true }).first().click();
    const dlg = page.locator("dialog[aria-label='keycloak']");
    await expect(dlg.getByText("http://127.0.0.1:8180")).toBeVisible();
    await expect(dlg.getByText("Copy the password")).toBeVisible();
  });

  test("an Ollama model is only pulled after confirming", async ({ page }) => {
    await openApp(page, "services");
    await page.locator("main .view").getByText("ollama", { exact: true }).first().click();
    await page.locator("dialog[aria-label='ollama']").getByText("Models", { exact: true }).click();
    const models = page.locator("dialog[aria-label='Models on ollama']");
    await expect(models.getByText("llama3.2:1b")).toBeVisible();
    await models.getByLabel("Model name").fill("qwen3:0.6b");
    await models.getByRole("button", { name: "Pull" }).click();
    const confirm = page.locator("dialog[aria-label='Download qwen3:0.6b?']");
    await expect(confirm).toBeVisible();
    await expect(models.getByText("qwen3:0.6b")).toHaveCount(0);
    await confirm.getByRole("button", { name: "Download" }).click();
    await expect(models.getByText("qwen3:0.6b")).toBeVisible();
  });
});

test("pgvector is enabled per database after confirming", async ({ page }) => {
  await openApp(page, "db-schemas");
  await page.getByRole("button", { name: "Enable pgvector" }).first().click();
  const confirm = page.locator("dialog").filter({ hasText: "CREATE EXTENSION vector" });
  await expect(confirm).toBeVisible();
  await confirm.getByRole("button", { name: "Enable", exact: true }).click();
  await expect(page.getByText(/Enabled pgvector in/)).toBeVisible();
});
