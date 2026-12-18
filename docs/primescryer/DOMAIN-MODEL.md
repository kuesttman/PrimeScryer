# PrimeScryer — Modelo de domínio do P0

- **Base:** commit `dcfbc6c72` (Scryer 0.23.3).
- **Tarefa:** `PSC-16`. Gate humano: nada aqui vira migration antes da aprovação do dono.
- **Corte:** fonte de catálogo M3U → snapshot → ofertas normalizadas → casamento com o acervo → comparação → revisão → plano de aquisição em dry-run. O P0 termina no dry-run: nenhum download é iniciado.
- **Documentos irmãos:** [PRD.md](PRD.md), [PIPELINES.md](PIPELINES.md), [ROADMAP.md](ROADMAP.md) e as ADRs em [adr/](adr/).
- **Evidência:** todo `caminho:linha` foi conferido no commit base. Marcas: **[L]** lido no código; **[I]** inferência.
- Itens marcados **[decisão do dono]** estão listados na [seção 17](#17-decisões-do-dono).

## 1. Regras fixas do P0

1. Crescer por adição. Nenhuma tabela do upstream muda. Tabelas novas têm prefixo `ps_` e vão na trilha de migrations do fork ([ADR 0001](adr/0001-crescer-por-adicao-e-trilha-ps.md)).
2. Área `catalog_sources`: job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`, eventos `CatalogSource*`. `JobKey::SourceImport` e `SOURCE_IMPORT_*` já existem e são outra coisa (`crates/scryer-application/src/jobs/definitions.rs:208`).
3. Metadados só pelo SMG. O casamento usa primeiro o catálogo local.
4. Fontes do P0: URL pública e upload de arquivo. Xtream (`player_api`) é P1 e entra pela mesma porta, sem mudar tabelas.
5. Segredo nunca entra em chave, log, evento, erro ou GraphQL. URL de fonte e URL de oferta são cifradas com `encrypt_value(key, value, label, require_key = true)` (`crates/scryer-infrastructure-crypto/src/config.rs:42`).
6. Canal ao vivo nunca vira aquisição. HLS e DASH são recusados na aquisição.
7. Comparador é função pura por dimensões. Plano em dry-run tem fingerprint e fica obsoleto se a entrada mudar.
8. Permissão: `AppPermission::ManageCatalogSettings` (`crates/scryer-domain/src/lib.rs:448`).
9. Parser M3U é a crate pura `primescryer-m3u`, sem banco e sem rede.

## 2. Glossário

| Termo | Significado | Entidade hoje | No P0 |
| --- | --- | --- | --- |
| Obra | Filme, série ou anime como um todo | `titles` / `Title` (`crates/scryer-domain/src/lib.rs:2175`) | Reuso, só leitura |
| Unidade | O que se possui ou falta: o filme, ou um episódio | Filme: o próprio `titles.id`. Episódio: `episodes` / `Episode` (`lib.rs:2481`) | `unit_id` = `episodes.id` ou `titles.id`; `unit_kind` = `episode` ou `movie` |
| Versão | Edição ou qualidade de uma unidade | Não existe; colunas de `media_files` | Fora do P0 (decisão do coordenador 1) |
| Instância física | Um arquivo no disco | `media_files` (+ `file_episode_map`) | Reuso, só leitura |
| Fonte | Catálogo externo configurado pelo operador | — | `ps_catalog_sources` |
| Snapshot | Uma leitura completa e validada da fonte, com geração | — | `ps_catalog_source_snapshots` |
| Oferta | Um item VOD da fonte, com identidade estável entre snapshots | — | `ps_catalog_offers` (identidade e presença) + `ps_catalog_offer_versions` (observação por geração) |
| Casamento | Ligação de uma oferta a uma obra ou unidade, com score e evidência | — | Decisão em `ps_catalog_offers.match_*`; candidatos em `ps_catalog_offer_candidates` |
| Veredito de comparação | Dimensões independentes de uma unidade e o rótulo derivado | — | `ps_catalog_comparisons` (+ fila `ps_catalog_comparison_queue`) |
| Item de revisão | Caso que pede decisão humana, com a decisão | `library_scan_unmatched_items` é outro fluxo | `ps_catalog_review_items` |
| Plano de aquisição | Seleção de unidades e ofertas com fingerprint, sem execução | Padrão `RenamePlan` (`crates/scryer-application/src/library/rename.rs:160`) | `ps_catalog_acquisition_plans` + `ps_catalog_acquisition_plan_items` |

## 3. Convenções de schema

- **IDs:** `TEXT` com UUID gerado pela aplicação, como no upstream (`titles.id`, baseline SQLite `crates/scryer/src/db/baselines/0341_baseline.sql:2484`). Gerações de snapshot são inteiros por fonte.
- **Tipos:** SQLite usa `TEXT` para datas (RFC 3339, UTC), `INTEGER` para inteiros e booleanos. PostgreSQL usa `timestamp with time zone`, `bigint`, `integer` e `boolean`. JSON é `text` nos dois, como em `media_issues` (`crates/scryer/src/db/migrations/0369_bad_file_reports.sql`).
- **Chave primária:** toda coluna de PK tem `NOT NULL` explícito, como exige a guarda `key_constraints.rs` (`crates/scryer-infrastructure-datastore/src/migrations/key_constraints.rs:11-16`).
- **Sem `CHECK` em enumeração aberta.** Mudar um `CHECK` no SQLite exige reconstruir a tabela. Reconstruir uma tabela-pai `ps_*` com `foreign_keys` ligado apaga as filhas em cascata (o `sqlx` liga `foreign_keys` por padrão e `crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262` não desliga) [L/I]. Enumerações são validadas na aplicação. `CHECK` só para conjuntos fechados (booleanos, faixas numéricas, aritmética de contagem).
- **Sem FK para tabelas do upstream** **[decisão do dono]**. `title_id`, `episode_id` e `library_id` são `TEXT` simples, como `media_issues.title_id` no upstream. Motivo: uma reconstrução de `titles` ou `episodes` no upstream apagaria as filhas `ps_*` em cascata, e o upstream não conhece essas filhas. A consistência vem do consumidor de eventos (`TitleDeleted`, `TitleUpdated`, `MediaFileDeleted`) e de uma varredura de órfãos limitada (seção 7).
- **FKs entre tabelas `ps_*`** usam `ON DELETE CASCADE` ou `SET NULL`. Só a trilha `ps` altera essas tabelas, e ela conhece as filhas.
- **Índices** começam com `ps_idx_`. Predicados de índice parcial são constantes no SQL, nunca parâmetro (o SQLite não usa índice parcial com predicado ligado a parâmetro).
- **Backup:** todas as tabelas `ps_*` são `Export`; o ledger `ps_schema_migrations` é `Ignore` (seção 16).

## 4. Tabelas do P0

```mermaid
erDiagram
  ps_catalog_sources ||--o{ ps_catalog_source_snapshots : "gera"
  ps_catalog_sources ||--o{ ps_catalog_offers : "oferece"
  ps_catalog_offers ||--o{ ps_catalog_offer_versions : "observada como"
  ps_catalog_offers ||--o{ ps_catalog_offer_candidates : "candidatos"
  ps_catalog_offers |o--o{ ps_catalog_comparisons : "melhor oferta"
  ps_catalog_sources ||--o{ ps_catalog_review_items : "revisões"
  ps_catalog_acquisition_plans ||--o{ ps_catalog_acquisition_plan_items : "itens"
```

### 4.1 `ps_catalog_sources`

- **Propósito:** configuração da fonte e ponteiro para o snapshot ativo.
- **Colunas-chave:** `adapter` (`m3u`; P1 `xtream`), `origin` (`url` ou `upload`), `url_encrypted` (`enc:v1:`; nulo em upload), `display_host` (só o host, para a tela), `url_revision` (sobe a cada troca de URL), `network_policy` (`public_only`; `private_allowed` fica para depois do primeiro corte), `acquisition_mode` (`disabled` por padrão; `permitted` só por ação explícita do operador), `sync_interval_seconds` (padrão 86 400, mínimo 3 600), `next_sync_at`, `http_etag` e `http_last_modified` (GET condicional), `last_generation` (alocador), `active_snapshot_id` e `active_generation`.
- **Únicas:** `name`. **FK composta** `(active_snapshot_id, id) → ps_catalog_source_snapshots (id, source_id)`: o snapshot ativo pertence à própria fonte, e apagar o snapshot ativo falha.
- **Índices:** `ps_idx_catalog_sources_due (next_sync_at, id) WHERE enabled = 1 AND next_sync_at IS NOT NULL` serve "fontes vencidas" no tick.
- **Limite de leitura:** no máximo 100 fontes por instância (`CATALOG_SOURCE_LIMIT_REACHED`). A listagem lê todas.
- **Retenção:** para sempre, até o operador apagar. Apagar a fonte apaga em cascata snapshots, ofertas, versões, candidatos e revisões da fonte. Só linhas `ps_*`; nenhum arquivo **[decisão do dono]**.

### 4.2 `ps_catalog_source_snapshots`

- **Propósito:** uma tentativa de leitura que escreveu algo, com contagens. Leitura sem mudança não cria linha (seção 9).
- **Colunas-chave:** `generation`, `trigger_source` (`scheduled`, `manual`, `upload`), `status` (`pending`, `active`, `superseded`, `failed`), `failure_reason` (código), `entries_read = entries_accepted + entries_rejected` (`CHECK`), `rejections_json` (mapa código → contagem, no máximo 32 chaves), `offers_new`, `offers_changed`, `offers_withdrawn`, `offers_returned`, `bytes_read`, `content_fingerprint`, `job_run_id` (id em `workflow_operations`, sem FK).
- **Únicas:** `(source_id, generation)`; `(id, source_id)` (alvo da FK do ponteiro); `ps_idx_catalog_source_snapshots_one_pending (source_id) WHERE status = 'pending'` garante um snapshot pendente por fonte.
- **FK:** `source_id → ps_catalog_sources ON DELETE CASCADE`.
- **Índices:** `UNIQUE (source_id, generation)` serve o histórico paginado por geração decrescente; `ps_idx_catalog_source_snapshots_pending (started_at, id) WHERE status = 'pending'` serve a recuperação no início de cada execução.
- **Limite:** histórico paginado, padrão 20, máximo 100.
- **Retenção:** o ativo e os 20 terminais mais novos por fonte; o resto é podado pelo próprio job.

### 4.3 `ps_catalog_offers`

- **Propósito:** identidade estável da oferta, presença no snapshot ativo e decisão de casamento.
- **Colunas-chave:** `offer_key` (seção 9), `key_scheme` (`provider_item`, `tvg_id`, `normalized`, `normalized_ordinal`), `provider_item_id` (id do item no provedor, sem credencial), `kind` (`movie`, `episode`, `unknown`; canal ao vivo não é gravado), `first_seen_generation`, `withdrawn_generation` e `withdrawn_at` (nulos quando presente), `match_status` (`pending`, `matched`, `review`, `unmatched`), `match_origin` (`auto`, `operator`), `matched_title_id`, `matched_episode_id`, `match_score`, `match_version_id`, `matcher_version`.
- **Únicas:** `(source_id, offer_key)`.
- **FK:** `source_id → ps_catalog_sources ON DELETE CASCADE`.
- **Índices e consultas:**
  - `UNIQUE (source_id, offer_key)`: busca do lote durante a ingestão; varredura por chave para calcular retiradas.
  - `ps_idx_catalog_offers_present (source_id, match_status, id) WHERE withdrawn_generation IS NULL`: listagem filtrada por estado de casamento.
  - `ps_idx_catalog_offers_withdrawn (source_id, withdrawn_generation, id) WHERE withdrawn_generation IS NOT NULL`: ofertas retiradas e poda.
  - `ps_idx_catalog_offers_first_seen (source_id, first_seen_generation)`: ofertas novas de uma geração e rollback.
  - `ps_idx_catalog_offers_pending (id) WHERE match_status = 'pending' AND withdrawn_generation IS NULL`: fila de casamento e `has_work`.
  - `ps_idx_catalog_offers_title (matched_title_id) WHERE matched_title_id IS NOT NULL`: eventos de título.
- **Visibilidade:** um leitor só vê `first_seen_generation <= active_generation`.
- **Limite:** página padrão 100, máximo 200, por cursor.
- **Retenção:** oferta retirada há mais de `history_retention_days` é podada, salvo se um item de plano em `draft` a referenciar.

### 4.4 `ps_catalog_offer_versions`

- **Propósito:** o que a fonte disse sobre a oferta em cada geração. A evidência antiga não é sobrescrita.
- **Colunas-chave:** `valid_from_generation`, `valid_to_generation` (nulo na versão corrente), `content_fingerprint`, `display_title` (até 512 caracteres), `match_key` (forma de busca do título, `scryer_domain::title_spelling::title_lookup_form`, `crates/scryer-domain/src/title_spelling.rs:380`), `year`, `season_number`, `episode_number`, `episode_end`, `absolute_number`, `group_title`, `quality_tier` (`sd`, `hd`, `fhd`, `uhd`), `language_hints_json`, `duration_seconds`, `transport` (`direct_file`, `hls`, `dash`, `unknown`, pela extensão; nunca por sondagem), `container_hint`, `external_ids_json`, `url_encrypted`, `url_revision`, `source_id` (desnormalizado para índice).
- **Únicas:** `(offer_id, valid_from_generation)`.
- **FK:** `offer_id → ps_catalog_offers ON DELETE CASCADE`.
- **Índices e consultas:**
  - `ps_idx_catalog_offer_versions_listing (source_id, match_key, offer_id) WHERE valid_to_generation IS NULL`: listagem por título e busca por prefixo.
  - `ps_idx_catalog_offer_versions_match_key (match_key) WHERE valid_to_generation IS NULL`: ofertas a recasar quando um título entra ou muda de nome.
  - `ps_idx_catalog_offer_versions_from (source_id, valid_from_generation)`: versões novas a casar e rollback.
  - `ps_idx_catalog_offer_versions_closed (source_id, valid_to_generation) WHERE valid_to_generation IS NOT NULL`: poda.
- **Visibilidade:** versão corrente = `valid_to_generation IS NULL AND valid_from_generation <= active_generation`.
- **Retenção:** versão fechada antes da geração do snapshot retido mais antigo é podada.

### 4.5 `ps_catalog_offer_candidates`

- **Propósito:** os até 5 melhores candidatos do casamento, com score, componentes e conflitos. É a evidência que a revisão mostra.
- **Colunas-chave:** `rank`, `offer_version_id`, `title_id`, `episode_id`, `score` (`CHECK 0..100`), `band` (`auto`, `review`, `reject`), `components_json`, `conflicts_json`, `matcher_version`, `input_fingerprint`.
- **PK:** `(offer_id, rank)`. **FK:** `offer_id → ps_catalog_offers ON DELETE CASCADE`.
- **Índice:** `ps_idx_catalog_offer_candidates_title (title_id, offer_id)`: título apagado ou alterado.
- **Retenção:** substituídos por inteiro a cada novo casamento da oferta; somem com a oferta.

### 4.6 `ps_catalog_comparisons` e `ps_catalog_comparison_queue`

- **Propósito:** o veredito por unidade que tem ao menos uma oferta casada (atual ou retirada), e a fila durável de unidades a recalcular.
- **Colunas-chave:** `unit_id` (PK), `unit_kind`, `title_id`, `library_id`, `facet`, `sort_key` (`titles.catalog_sort_key` + temporada e episódio com zeros), as seis dimensões (seção 11), `outcome` (rótulo derivado, nunca fonte de verdade), `best_offer_id`, `matched_offer_count`, `reasons_json`, `input_fingerprint`, `evaluator_version`.
- **FK:** `best_offer_id → ps_catalog_offers ON DELETE SET NULL`.
- **Índices:** `(outcome, sort_key, unit_id)` e `(library_id, outcome, sort_key, unit_id)` para a listagem paginada; `(title_id, unit_id)` para recalcular por título; `(best_offer_id) WHERE best_offer_id IS NOT NULL` para a FK.
- **Fila:** `ps_catalog_comparison_queue (unit_id PK, unit_kind, title_id, enqueued_at)`, índice `(enqueued_at, unit_id)`. Inserção idempotente (`ON CONFLICT DO NOTHING`); a linha sai na mesma transação que grava o veredito.
- **Limite:** página padrão 100, máximo 200. Resumo por `GROUP BY outcome`.
- **Retenção:** projeção. A linha some quando a unidade perde a última oferta casada. Unidades sem oferta nenhuma ficam fora do P0; "faltante sem fonte" sem oferta é a lista de wanted do upstream.

### 4.7 `ps_catalog_review_items`

- **Propósito:** casos que pedem decisão humana e a decisão tomada. A decisão vale por `(source_id, offer_key)`, então sobrevive a novas versões e a uma oferta que sai e volta.
- **Colunas-chave:** `offer_key`, `offer_id` (nulo se a oferta foi podada), `offer_version_id`, `reason` (`CATALOG_SOURCE_REVIEW_*`), `status` (`open`, `resolved`, `superseded`), `input_fingerprint`, `resolution` (`accept_candidate`, `choose_title`, `reject_match`, `ignore_offer`), `resolved_title_id`, `resolved_episode_id`, `resolved_by_user_id`, `resolved_at`, `revision`.
- **Únicas:** `ps_idx_catalog_review_items_one_open (source_id, offer_key) WHERE status = 'open'`.
- **FK:** `source_id → ps_catalog_sources ON DELETE CASCADE`; `offer_id → ps_catalog_offers ON DELETE SET NULL`.
- **Índices:** `(status, created_at, id)` para a Review Inbox; `(source_id, offer_key, status, resolved_at)` para o casamento ler decisões em lote; `(offer_id) WHERE offer_id IS NOT NULL` para a FK.
- **Limite:** página padrão 50, máximo 100; resolução em lote até 100 itens.
- **Retenção:** `resolved` fica para sempre (é decisão do operador). `superseded` é podado após `history_retention_days`.

### 4.8 `ps_catalog_acquisition_plans` e `ps_catalog_acquisition_plan_items`

- **Propósito:** plano em dry-run. No P0 nunca é executado.
- **Plano:** `status` (`draft`, `stale`, `expired`, `discarded`), `scope_json`, `fingerprint`, `item_count`, `excluded_count`, `estimated_bytes` (nulo quando a fonte não informa tamanho), `stale_reason`, `created_by_user_id`, `expires_at` (24 h).
- **Itens:** PK `(plan_id, ordinal)`; única `(plan_id, unit_id)`; `unit_id`, `unit_kind`, `title_id`, `source_id`, `offer_id`, `offer_version_id`, `decision` (`include`, `exclude`), `exclusion_reason`, `comparison_fingerprint`.
- **FK:** `plan_id → plans ON DELETE CASCADE`; `offer_id → ps_catalog_offers ON DELETE SET NULL`.
- **Índices:** `(status, created_at, id)` para listar; `(expires_at, id) WHERE status = 'draft'` para expirar; `(source_id, plan_id) WHERE source_id IS NOT NULL` para marcar planos obsoletos quando a fonte muda; `(offer_id) WHERE offer_id IS NOT NULL` para a FK.
- **Limite:** até 2 500 itens por plano (`CATALOG_SOURCE_PLAN_TOO_LARGE`); itens paginados, padrão 100, máximo 500.
- **Retenção:** planos fora de `draft` são podados após `history_retention_days`.

### 4.9 Classificação de backup

| Tabela | Classe | Motivo |
| --- | --- | --- |
| Todas as `ps_catalog_*` | `Export` | Decisões e planos referenciam ofertas por FK; `ResetOnRestore` numa tabela-pai quebraria a FK das filhas exportadas. O volume é limitado e o restore fica consistente. |
| `ps_schema_migrations` | `Ignore` | Igual a `_sqlx_migrations`: o alvo do restore já foi migrado pelo mesmo binário. |

As colunas `enc:v1:` seguem o mesmo caminho das demais colunas cifradas exportadas pelo upstream, como `user_list_accounts` (`crates/scryer-application/src/security/backup_bundle.rs:459`).

## 5. DDL — SQLite (`crates/scryer/src/db/primescryer/sqlite/0001_catalog_sources.sql`)

```sql
-- Catalog sources, snapshots, offers, matching, comparison, review and dry-run plans.
-- No foreign key reaches an upstream table: an upstream rebuild of titles or
-- episodes would cascade into these rows. Open enumerations carry no CHECK,
-- because changing one in SQLite means rebuilding the table.
CREATE TABLE ps_catalog_sources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    adapter TEXT NOT NULL,
    origin TEXT NOT NULL,
    url_encrypted TEXT,
    display_host TEXT,
    url_revision INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy TEXT NOT NULL DEFAULT 'public_only',
    acquisition_mode TEXT NOT NULL DEFAULT 'disabled',
    sync_interval_seconds INTEGER NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds >= 3600),
    next_sync_at TEXT,
    last_checked_at TEXT,
    http_etag TEXT,
    http_last_modified TEXT,
    last_generation INTEGER NOT NULL DEFAULT 0,
    active_snapshot_id TEXT,
    active_generation INTEGER,
    created_by_user_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK ((active_snapshot_id IS NULL) = (active_generation IS NULL)),
    FOREIGN KEY (active_snapshot_id, id) REFERENCES ps_catalog_source_snapshots (id, source_id)
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    trigger_source TEXT NOT NULL,
    status TEXT NOT NULL,
    failure_reason TEXT,
    entries_read INTEGER NOT NULL DEFAULT 0,
    entries_accepted INTEGER NOT NULL DEFAULT 0,
    entries_rejected INTEGER NOT NULL DEFAULT 0,
    rejections_json TEXT NOT NULL DEFAULT '{}',
    offers_new INTEGER NOT NULL DEFAULT 0,
    offers_changed INTEGER NOT NULL DEFAULT 0,
    offers_withdrawn INTEGER NOT NULL DEFAULT 0,
    offers_returned INTEGER NOT NULL DEFAULT 0,
    bytes_read INTEGER NOT NULL DEFAULT 0,
    content_fingerprint TEXT,
    job_run_id TEXT,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    activated_at TEXT,
    superseded_at TEXT,
    CHECK (entries_read = entries_accepted + entries_rejected),
    UNIQUE (id, source_id),
    UNIQUE (source_id, generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_pending
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'pending';
CREATE INDEX ps_idx_catalog_source_snapshots_pending
    ON ps_catalog_source_snapshots (started_at, id) WHERE status = 'pending';

CREATE TABLE ps_catalog_offers (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL,
    key_scheme TEXT NOT NULL,
    provider_item_id TEXT,
    kind TEXT NOT NULL,
    first_seen_generation INTEGER NOT NULL,
    withdrawn_generation INTEGER,
    withdrawn_at TEXT,
    match_status TEXT NOT NULL DEFAULT 'pending',
    match_origin TEXT,
    matched_title_id TEXT,
    matched_episode_id TEXT,
    match_score INTEGER CHECK (match_score BETWEEN 0 AND 100),
    match_version_id TEXT,
    matcher_version TEXT,
    matched_at TEXT,
    UNIQUE (source_id, offer_key)
);
CREATE INDEX ps_idx_catalog_offers_present ON ps_catalog_offers (source_id, match_status, id)
    WHERE withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_withdrawn ON ps_catalog_offers (source_id, withdrawn_generation, id)
    WHERE withdrawn_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_first_seen ON ps_catalog_offers (source_id, first_seen_generation);
CREATE INDEX ps_idx_catalog_offers_pending ON ps_catalog_offers (id)
    WHERE match_status = 'pending' AND withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (matched_title_id)
    WHERE matched_title_id IS NOT NULL;

CREATE TABLE ps_catalog_offer_versions (
    id TEXT PRIMARY KEY NOT NULL,
    offer_id TEXT NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    source_id TEXT NOT NULL,
    valid_from_generation INTEGER NOT NULL,
    valid_to_generation INTEGER,
    content_fingerprint TEXT NOT NULL,
    display_title TEXT NOT NULL,
    match_key TEXT NOT NULL,
    year INTEGER,
    season_number INTEGER,
    episode_number INTEGER,
    episode_end INTEGER,
    absolute_number INTEGER,
    group_title TEXT,
    quality_tier TEXT,
    language_hints_json TEXT NOT NULL DEFAULT '[]',
    duration_seconds INTEGER,
    transport TEXT NOT NULL,
    container_hint TEXT,
    external_ids_json TEXT NOT NULL DEFAULT '[]',
    url_encrypted TEXT NOT NULL,
    url_revision INTEGER NOT NULL,
    observed_at TEXT NOT NULL,
    CHECK (valid_to_generation IS NULL OR valid_to_generation > valid_from_generation),
    UNIQUE (offer_id, valid_from_generation)
);
CREATE INDEX ps_idx_catalog_offer_versions_listing
    ON ps_catalog_offer_versions (source_id, match_key, offer_id) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_versions_match_key
    ON ps_catalog_offer_versions (match_key) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_versions_from
    ON ps_catalog_offer_versions (source_id, valid_from_generation);
CREATE INDEX ps_idx_catalog_offer_versions_closed
    ON ps_catalog_offer_versions (source_id, valid_to_generation) WHERE valid_to_generation IS NOT NULL;

CREATE TABLE ps_catalog_offer_candidates (
    offer_id TEXT NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    rank INTEGER NOT NULL CHECK (rank BETWEEN 1 AND 5),
    offer_version_id TEXT NOT NULL,
    title_id TEXT NOT NULL,
    episode_id TEXT,
    score INTEGER NOT NULL CHECK (score BETWEEN 0 AND 100),
    band TEXT NOT NULL,
    components_json TEXT NOT NULL,
    conflicts_json TEXT NOT NULL DEFAULT '[]',
    matcher_version TEXT NOT NULL,
    input_fingerprint TEXT NOT NULL,
    evaluated_at TEXT NOT NULL,
    PRIMARY KEY (offer_id, rank)
);
CREATE INDEX ps_idx_catalog_offer_candidates_title ON ps_catalog_offer_candidates (title_id, offer_id);

CREATE TABLE ps_catalog_comparisons (
    unit_id TEXT PRIMARY KEY NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    library_id TEXT,
    facet TEXT NOT NULL,
    sort_key TEXT NOT NULL,
    expectation TEXT NOT NULL,
    possession TEXT NOT NULL,
    quality TEXT NOT NULL,
    offer_state TEXT NOT NULL,
    eligibility TEXT NOT NULL,
    workflow TEXT NOT NULL,
    outcome TEXT NOT NULL,
    best_offer_id TEXT REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    matched_offer_count INTEGER NOT NULL,
    reasons_json TEXT NOT NULL DEFAULT '[]',
    input_fingerprint TEXT NOT NULL,
    evaluator_version TEXT NOT NULL,
    evaluated_at TEXT NOT NULL
);
CREATE INDEX ps_idx_catalog_comparisons_outcome ON ps_catalog_comparisons (outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_library
    ON ps_catalog_comparisons (library_id, outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_title ON ps_catalog_comparisons (title_id, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_best_offer ON ps_catalog_comparisons (best_offer_id)
    WHERE best_offer_id IS NOT NULL;

CREATE TABLE ps_catalog_comparison_queue (
    unit_id TEXT PRIMARY KEY NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    enqueued_at TEXT NOT NULL
);
CREATE INDEX ps_idx_catalog_comparison_queue_order ON ps_catalog_comparison_queue (enqueued_at, unit_id);

CREATE TABLE ps_catalog_review_items (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL,
    offer_id TEXT REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_version_id TEXT,
    reason TEXT NOT NULL,
    status TEXT NOT NULL,
    input_fingerprint TEXT NOT NULL,
    resolution TEXT,
    resolved_title_id TEXT,
    resolved_episode_id TEXT,
    resolved_by_user_id TEXT,
    resolved_at TEXT,
    revision INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_open
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'open';
CREATE INDEX ps_idx_catalog_review_items_inbox ON ps_catalog_review_items (status, created_at, id);
CREATE INDEX ps_idx_catalog_review_items_key
    ON ps_catalog_review_items (source_id, offer_key, status, resolved_at);
CREATE INDEX ps_idx_catalog_review_items_offer ON ps_catalog_review_items (offer_id)
    WHERE offer_id IS NOT NULL;

CREATE TABLE ps_catalog_acquisition_plans (
    id TEXT PRIMARY KEY NOT NULL,
    status TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    item_count INTEGER NOT NULL,
    excluded_count INTEGER NOT NULL,
    estimated_bytes INTEGER,
    stale_reason TEXT,
    created_by_user_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX ps_idx_catalog_acquisition_plans_status
    ON ps_catalog_acquisition_plans (status, created_at, id);
CREATE INDEX ps_idx_catalog_acquisition_plans_expiry
    ON ps_catalog_acquisition_plans (expires_at, id) WHERE status = 'draft';

CREATE TABLE ps_catalog_acquisition_plan_items (
    plan_id TEXT NOT NULL REFERENCES ps_catalog_acquisition_plans (id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    unit_id TEXT NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    source_id TEXT,
    offer_id TEXT REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_version_id TEXT,
    decision TEXT NOT NULL,
    exclusion_reason TEXT,
    comparison_fingerprint TEXT NOT NULL,
    PRIMARY KEY (plan_id, ordinal),
    UNIQUE (plan_id, unit_id)
);
CREATE INDEX ps_idx_catalog_acquisition_plan_items_source
    ON ps_catalog_acquisition_plan_items (source_id, plan_id) WHERE source_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_acquisition_plan_items_offer
    ON ps_catalog_acquisition_plan_items (offer_id) WHERE offer_id IS NOT NULL;
```

## 6. DDL — PostgreSQL (`crates/scryer/src/db/primescryer/postgres/0001_catalog_sources.sql`)

Mesma semântica. Diferenças: tipos, `boolean` e a FK do ponteiro ativo criada depois da tabela de snapshots (o PostgreSQL não aceita referência adiante).

```sql
CREATE TABLE ps_catalog_sources (
    id text PRIMARY KEY NOT NULL,
    name text NOT NULL,
    adapter text NOT NULL,
    origin text NOT NULL,
    url_encrypted text,
    display_host text,
    url_revision bigint NOT NULL DEFAULT 0,
    enabled boolean NOT NULL DEFAULT true,
    network_policy text NOT NULL DEFAULT 'public_only',
    acquisition_mode text NOT NULL DEFAULT 'disabled',
    sync_interval_seconds bigint NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds >= 3600),
    next_sync_at timestamp with time zone,
    last_checked_at timestamp with time zone,
    http_etag text,
    http_last_modified text,
    last_generation bigint NOT NULL DEFAULT 0,
    active_snapshot_id text,
    active_generation bigint,
    created_by_user_id text,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    CHECK ((active_snapshot_id IS NULL) = (active_generation IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id text PRIMARY KEY NOT NULL,
    source_id text NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation bigint NOT NULL,
    trigger_source text NOT NULL,
    status text NOT NULL,
    failure_reason text,
    entries_read bigint NOT NULL DEFAULT 0,
    entries_accepted bigint NOT NULL DEFAULT 0,
    entries_rejected bigint NOT NULL DEFAULT 0,
    rejections_json text NOT NULL DEFAULT '{}',
    offers_new bigint NOT NULL DEFAULT 0,
    offers_changed bigint NOT NULL DEFAULT 0,
    offers_withdrawn bigint NOT NULL DEFAULT 0,
    offers_returned bigint NOT NULL DEFAULT 0,
    bytes_read bigint NOT NULL DEFAULT 0,
    content_fingerprint text,
    job_run_id text,
    started_at timestamp with time zone NOT NULL,
    completed_at timestamp with time zone,
    activated_at timestamp with time zone,
    superseded_at timestamp with time zone,
    CHECK (entries_read = entries_accepted + entries_rejected),
    UNIQUE (id, source_id),
    UNIQUE (source_id, generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_pending
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'pending';
CREATE INDEX ps_idx_catalog_source_snapshots_pending
    ON ps_catalog_source_snapshots (started_at, id) WHERE status = 'pending';
ALTER TABLE ps_catalog_sources ADD CONSTRAINT ps_fk_catalog_sources_active_snapshot
    FOREIGN KEY (active_snapshot_id, id) REFERENCES ps_catalog_source_snapshots (id, source_id);

CREATE TABLE ps_catalog_offers (
    id text PRIMARY KEY NOT NULL,
    source_id text NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text NOT NULL,
    key_scheme text NOT NULL,
    provider_item_id text,
    kind text NOT NULL,
    first_seen_generation bigint NOT NULL,
    withdrawn_generation bigint,
    withdrawn_at timestamp with time zone,
    match_status text NOT NULL DEFAULT 'pending',
    match_origin text,
    matched_title_id text,
    matched_episode_id text,
    match_score integer CHECK (match_score BETWEEN 0 AND 100),
    match_version_id text,
    matcher_version text,
    matched_at timestamp with time zone,
    UNIQUE (source_id, offer_key)
);
CREATE INDEX ps_idx_catalog_offers_present ON ps_catalog_offers (source_id, match_status, id)
    WHERE withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_withdrawn ON ps_catalog_offers (source_id, withdrawn_generation, id)
    WHERE withdrawn_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_first_seen ON ps_catalog_offers (source_id, first_seen_generation);
CREATE INDEX ps_idx_catalog_offers_pending ON ps_catalog_offers (id)
    WHERE match_status = 'pending' AND withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (matched_title_id)
    WHERE matched_title_id IS NOT NULL;

CREATE TABLE ps_catalog_offer_versions (
    id text PRIMARY KEY NOT NULL,
    offer_id text NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    source_id text NOT NULL,
    valid_from_generation bigint NOT NULL,
    valid_to_generation bigint,
    content_fingerprint text NOT NULL,
    display_title text NOT NULL,
    match_key text NOT NULL,
    year integer,
    season_number integer,
    episode_number integer,
    episode_end integer,
    absolute_number integer,
    group_title text,
    quality_tier text,
    language_hints_json text NOT NULL DEFAULT '[]',
    duration_seconds integer,
    transport text NOT NULL,
    container_hint text,
    external_ids_json text NOT NULL DEFAULT '[]',
    url_encrypted text NOT NULL,
    url_revision bigint NOT NULL,
    observed_at timestamp with time zone NOT NULL,
    CHECK (valid_to_generation IS NULL OR valid_to_generation > valid_from_generation),
    UNIQUE (offer_id, valid_from_generation)
);
CREATE INDEX ps_idx_catalog_offer_versions_listing
    ON ps_catalog_offer_versions (source_id, match_key, offer_id) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_versions_match_key
    ON ps_catalog_offer_versions (match_key) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_versions_from
    ON ps_catalog_offer_versions (source_id, valid_from_generation);
CREATE INDEX ps_idx_catalog_offer_versions_closed
    ON ps_catalog_offer_versions (source_id, valid_to_generation) WHERE valid_to_generation IS NOT NULL;

CREATE TABLE ps_catalog_offer_candidates (
    offer_id text NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    rank integer NOT NULL CHECK (rank BETWEEN 1 AND 5),
    offer_version_id text NOT NULL,
    title_id text NOT NULL,
    episode_id text,
    score integer NOT NULL CHECK (score BETWEEN 0 AND 100),
    band text NOT NULL,
    components_json text NOT NULL,
    conflicts_json text NOT NULL DEFAULT '[]',
    matcher_version text NOT NULL,
    input_fingerprint text NOT NULL,
    evaluated_at timestamp with time zone NOT NULL,
    PRIMARY KEY (offer_id, rank)
);
CREATE INDEX ps_idx_catalog_offer_candidates_title ON ps_catalog_offer_candidates (title_id, offer_id);

CREATE TABLE ps_catalog_comparisons (
    unit_id text PRIMARY KEY NOT NULL,
    unit_kind text NOT NULL,
    title_id text NOT NULL,
    library_id text,
    facet text NOT NULL,
    sort_key text COLLATE "C" NOT NULL,
    expectation text NOT NULL,
    possession text NOT NULL,
    quality text NOT NULL,
    offer_state text NOT NULL,
    eligibility text NOT NULL,
    workflow text NOT NULL,
    outcome text NOT NULL,
    best_offer_id text REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    matched_offer_count integer NOT NULL,
    reasons_json text NOT NULL DEFAULT '[]',
    input_fingerprint text NOT NULL,
    evaluator_version text NOT NULL,
    evaluated_at timestamp with time zone NOT NULL
);
CREATE INDEX ps_idx_catalog_comparisons_outcome ON ps_catalog_comparisons (outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_library
    ON ps_catalog_comparisons (library_id, outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_title ON ps_catalog_comparisons (title_id, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_best_offer ON ps_catalog_comparisons (best_offer_id)
    WHERE best_offer_id IS NOT NULL;

CREATE TABLE ps_catalog_comparison_queue (
    unit_id text PRIMARY KEY NOT NULL,
    unit_kind text NOT NULL,
    title_id text NOT NULL,
    enqueued_at timestamp with time zone NOT NULL
);
CREATE INDEX ps_idx_catalog_comparison_queue_order ON ps_catalog_comparison_queue (enqueued_at, unit_id);

CREATE TABLE ps_catalog_review_items (
    id text PRIMARY KEY NOT NULL,
    source_id text NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text NOT NULL,
    offer_id text REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_version_id text,
    reason text NOT NULL,
    status text NOT NULL,
    input_fingerprint text NOT NULL,
    resolution text,
    resolved_title_id text,
    resolved_episode_id text,
    resolved_by_user_id text,
    resolved_at timestamp with time zone,
    revision bigint NOT NULL DEFAULT 0,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL
);
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_open
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'open';
CREATE INDEX ps_idx_catalog_review_items_inbox ON ps_catalog_review_items (status, created_at, id);
CREATE INDEX ps_idx_catalog_review_items_key
    ON ps_catalog_review_items (source_id, offer_key, status, resolved_at);
CREATE INDEX ps_idx_catalog_review_items_offer ON ps_catalog_review_items (offer_id)
    WHERE offer_id IS NOT NULL;

CREATE TABLE ps_catalog_acquisition_plans (
    id text PRIMARY KEY NOT NULL,
    status text NOT NULL,
    scope_json text NOT NULL,
    fingerprint text NOT NULL,
    item_count integer NOT NULL,
    excluded_count integer NOT NULL,
    estimated_bytes bigint,
    stale_reason text,
    created_by_user_id text NOT NULL,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    expires_at timestamp with time zone NOT NULL
);
CREATE INDEX ps_idx_catalog_acquisition_plans_status
    ON ps_catalog_acquisition_plans (status, created_at, id);
CREATE INDEX ps_idx_catalog_acquisition_plans_expiry
    ON ps_catalog_acquisition_plans (expires_at, id) WHERE status = 'draft';

CREATE TABLE ps_catalog_acquisition_plan_items (
    plan_id text NOT NULL REFERENCES ps_catalog_acquisition_plans (id) ON DELETE CASCADE,
    ordinal integer NOT NULL,
    unit_id text NOT NULL,
    unit_kind text NOT NULL,
    title_id text NOT NULL,
    source_id text,
    offer_id text REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_version_id text,
    decision text NOT NULL,
    exclusion_reason text,
    comparison_fingerprint text NOT NULL,
    PRIMARY KEY (plan_id, ordinal),
    UNIQUE (plan_id, unit_id)
);
CREATE INDEX ps_idx_catalog_acquisition_plan_items_source
    ON ps_catalog_acquisition_plan_items (source_id, plan_id) WHERE source_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_acquisition_plan_items_offer
    ON ps_catalog_acquisition_plan_items (offer_id) WHERE offer_id IS NOT NULL;
```

`sort_key` usa `COLLATE "C"` no PostgreSQL para ordenar como o SQLite (byte a byte), no mesmo espírito de `folder_path_key COLLATE "C"` no upstream. O ledger `ps_schema_migrations` é criado pelo runner da trilha (`PSC-17`, parte 2), não por esta migration.

## 7. Volume e desempenho

Dimensionamento: 500 mil ofertas por snapshot, 50 mil títulos no acervo, até 1 milhão de entradas lidas por fonte (`CATALOG_SOURCE_TOO_MANY_ENTRIES` acima disso).

- **Ingestão em streaming.** O corpo HTTP é lido em pedaços (`response.chunk()`), com limite de bytes contado durante a leitura. Não se usa `read_body_bounded` (`crates/scryer-outbound-http/src/lib.rs:1200`), porque ele junta o corpo inteiro num `Vec`. O parser recebe pedaços e devolve entradas; limites: 512 MiB por fonte, 64 KiB por linha, 8 KiB por atributo, 1 milhão de entradas.
- **Lotes de 2 000 entradas.** Por lote: uma leitura `SELECT id, offer_key, content_fingerprint … WHERE source_id = ? AND offer_key IN (…)` servida por `UNIQUE (source_id, offer_key)`; uma transação com as inserções de ofertas novas e versões novas. Listas de IDs são fatiadas abaixo de 32 766 binds (SQLite) e 65 535 (PostgreSQL).
- **Escrita proporcional à mudança.** Oferta igual não gera escrita. Oferta nova grava identidade e versão com `first_seen_generation = g` e `valid_from_generation = g`, invisíveis enquanto o ativo for menor que `g`. Oferta mudada grava só a versão nova; o fechamento da versão antiga fica para o commit.
- **Retiradas sem consulta por item.** As chaves vistas ficam num conjunto em memória de 16 bytes por chave (cerca de 12 MB para 500 mil). Ao fim, uma varredura por `offer_key` em páginas de 10 000 (índice único) lista as presentes não vistas.
- **Troca atômica.** Uma transação curta: fecha as versões substituídas (`valid_to_generation = g`), marca retiradas e retornos, troca `active_snapshot_id`/`active_generation`, marca o snapshot anterior `superseded`, marca planos `draft` da fonte como `stale` (índice `(source_id, plan_id)`), enfileira as unidades afetadas e grava o evento com `append_domain_event_tx` (`crates/scryer-infrastructure-workflow/src/workflow/stores/core.rs:111`). O tamanho da transação é o delta, não a lista.
- **Falha e retomada.** Uma geração `g` falha é desfeita por dois comandos indexados e idempotentes: apagar versões com `valid_from_generation = g` e ofertas com `first_seen_generation = g`. A recuperação roda no início de cada execução para todo snapshot `pending` e marca-o `failed` com `CATALOG_SOURCE_SYNC_INTERRUPTED`. Isso combina com `reconcile_interrupted_job_runs`, que marca a execução interrompida como `failed`.
- **Casamento sem laço de consulta.** Por lote de 2 000 ofertas: formas de busca distintas em `TitleRepository::find_titles_by_lookup_key_shapes_batch` e IDs externos em `find_titles_by_external_ids_batch` (`crates/scryer-application/src/ports.rs:2670`, `:2730`), ambos servidos pela projeção indexada `title_search_terms` (`crates/scryer-application/src/import/title_resolution.rs:25-32`); episódios candidatos numa só leitura por tuplas `(title_id, season, episode)`; decisões de revisão por `(source_id, offer_key)`. Score em memória sobre no máximo 5 candidatos por oferta: custo O(ofertas × 5).
- **Comparação em lote.** Até 1 000 unidades da fila por lote. Cinco leituras por lote (expectativa, posse, qualidade, workflow, ofertas por unidade), cada uma por `IN` fatiado. Mapas por `unit_id` e `title_id` montados uma vez por lote. Nada de varrer o catálogo para julgar uma unidade.
- **Disponibilidade do root.** Calculada uma vez por root por passada (estado entregue por `PSC-21`; hoje `library_root_state`, `crates/scryer-application/src/library/scan/title_scan.rs:143`). Nenhum `lstat` por título ou arquivo.
- **Faceta desativada.** Cada passada lê `disabled_facets()` uma vez (`crates/scryer-application/src/settings/runtime/general.rs:320`) e deixa de fora unidades dessa faceta.
- **Ocioso não escreve.** O tick só roda se houver trabalho: fonte vencida, oferta `pending`, fila de comparação não vazia, cursor de eventos atrás do último evento relevante, ou algo a podar. Cada teste é um `EXISTS` indexado.
- **Poda limitada.** Lotes de 5 000 linhas por execução: snapshots além dos 20 retidos, versões fechadas antes do snapshot retido mais antigo, ofertas retiradas além da retenção, itens `superseded`, planos terminais. Órfãos (título apagado sem evento consumido) saem por anti-join fatiado com `titles` após cada snapshot ativado.
- **Ordem de grandeza** [I]: cerca de 1 KB por oferta com versão e índices, ou cerca de 0,5 GB para 500 mil ofertas no SQLite. `PSC-30` mede e registra.

## 8. Máquinas de estado

**Fonte.** `enabled` e `disabled`. O operador alterna. Fonte de URL desativada não é agendada; fonte de upload nunca é agendada. Apagar é ação do operador com confirmação digitada.

**Sincronização (uma execução do job ou um upload).**

```mermaid
stateDiagram-v2
  [*] --> Recuperando: início da execução
  Recuperando --> Buscando: pendentes desfeitos
  Buscando --> SemMudanca: 304 ou conteúdo igual
  Buscando --> Ingerindo: há mudança
  Buscando --> Falhou: rede, SSRF, limite, HLS, vazio
  Ingerindo --> Confirmando: fim do fluxo validado
  Ingerindo --> Falhou: truncado, limite, retirada em massa
  Confirmando --> Ativado: transação de troca
  SemMudanca --> [*]: só next_sync_at e last_checked_at
  Ativado --> [*]
  Falhou --> [*]: geração desfeita; ativo intacto
```

**Snapshot.** `pending → active` (commit), `pending → failed` (erro, cancelamento ou reinício), `active → superseded` (outro ativado). Um `pending` nunca é promovido depois de um reinício.

**Casamento da oferta.** `pending → matched | review | unmatched` pelo job. `review → matched | unmatched` pela resolução do operador. Qualquer estado volta a `pending` quando surge versão nova da oferta, quando um título com a mesma `match_key` entra ou muda de nome, ou quando o título casado é apagado.

**Item de revisão.**

```mermaid
stateDiagram-v2
  [*] --> open: casamento em faixa de revisão ou conflito
  open --> resolved: operador decide (revision confere)
  open --> superseded: versão nova muda a entrada, ou oferta retirada
  resolved --> open: operador reabre
  resolved --> resolved: mesma decisão repetida (idempotente)
```

**Plano.** `draft → stale` (snapshot novo da fonte, mudança na comparação, ou revalidação com fingerprint diferente), `draft → expired` (24 h), `draft → discarded` (operador). No P0 não existe estado de execução; qualquer tentativa recebe `CATALOG_SOURCE_PLAN_EXECUTION_UNAVAILABLE`. A saída do dry-run depende do gate do dono sobre direitos de aquisição.

## 9. Chave de oferta e idempotência

A chave é `blake3_identity_hex(HashDomain::CatalogSourceOfferKey, …)` (`crates/scryer-application/src/helpers.rs:471`), truncada em 32 caracteres hex, sobre uma tupla canônica. Nada da tupla contém credencial **[decisão do dono]**. Hierarquia, primeiro que se aplica:

1. **`provider_item`:** a URL tem a forma Xtream `/{movie|series}/{usuário}/{senha}/{id}.{ext}`. Tupla: `xtream`, tipo, `id`. Os segmentos de usuário e senha são descartados. O adaptador Xtream do P1 produz a mesma tupla, então trocar M3U por Xtream mantém as ofertas.
2. **`tvg_id`:** atributo `tvg-id` não vazio e único no snapshot. Tupla: `tvg`, tipo, valor.
3. **`normalized`:** tupla `tipo`, `match_key`, ano, temporada, episódio e variante (tokens de qualidade e idioma do título, por exemplo `4k`, `dub`, `leg`).
4. **`normalized_ordinal`:** colisão de (3) no mesmo snapshot. Acrescenta-se a ordem entre as colidentes, ordenadas pelo fingerprint de conteúdo. É a chave menos estável; a tela mostra o esquema.

A URL bruta nunca é chave nem entra em hash. O fingerprint de conteúdo (`HashDomain::CatalogSourceOfferContent`) cobre os campos normalizados, a URL **redigida** e `url_revision` da fonte. Trocar a URL da fonte sobe `url_revision` e regrava as versões uma vez. Limitação conhecida: token que o provedor gira sozinho numa posição redigida não é detectado; no P0 a URL da oferta nunca é usada. O P1 precisa revalidar a URL antes de qualquer aquisição ([ADR 0004](adr/0004-segredos-de-fonte-e-politica-de-rede.md)).

**Lista sem mudança.**

1. GET condicional com `http_etag`/`http_last_modified`. Resposta 304: grava só `last_checked_at` e `next_sync_at`.
2. Sem 304: o parser lê tudo e o diff por lote só lê do banco. A geração é alocada em memória; a linha do snapshot só é inserida antes da primeira escrita de oferta. Sem oferta nova, mudada, retirada ou de volta: nenhuma linha de snapshot, oferta ou versão; só `last_checked_at` e `next_sync_at`. Nenhum evento.
3. O fingerprint do snapshot (`HashDomain::CatalogSourceSnapshotContent`) é calculado sobre as chaves e fingerprints de conteúdo aceitos, em ordem de chave. Ele registra o que ficou ativo; não é usado para pular trabalho, porque ordem de linhas mudada não é mudança.

**Duplicatas no mesmo snapshot.** Mesma chave e mesmo conteúdo: uma oferta, a repetição conta como `CATALOG_SOURCE_ENTRY_DUPLICATE`. Mesma chave e conteúdo diferente: vence a primeira, a outra conta como `CATALOG_SOURCE_ENTRY_KEY_CONFLICT`.

**Proteções de ativação.** Snapshot com zero entradas aceitas não é ativado (`CATALOG_SOURCE_EMPTY`), como em Lists, onde fetch vazio não marca saída. Snapshot que retiraria mais de 50% das ofertas presentes também não, salvo se o operador pedir a sincronização com `allowMassWithdrawal` (`CATALOG_SOURCE_MASS_WITHDRAWAL`). Retirar oferta nunca apaga título nem arquivo.

## 10. Casamento e score

**Ordem de evidência.** (1) Decisão `resolved` do operador para `(source_id, offer_key)`; (2) ID externo explícito da entrada (`tvg-id` com `tmdb`/`imdb`/`tvdb`, ou `[tmdbid-N]` no título); (3) forma de busca do título em `title_search_terms`; (4) faixa relaxada de grafia já existente (`crates/scryer-application/src/library/title_matching/relaxed.rs`). O SMG não é consultado no P0: obra fora do acervo fica `unmatched` (decisão do coordenador 4).

**Pesos.** Os de filme são os do score do legado (`PSC-15`, seção 2.2). Em episódio, 5 pontos saem do ano e vão para o episódio, porque o ano do episódio raramente vem na lista. Componente sem evidência sai da conta.

| Componente | Filme | Episódio | Regra |
| --- | --- | --- | --- |
| Identidade | 45 | 35 | ID externo igual: máximo. Forma de busca igual: 0,9. Forma do ano removido igual: 0,8. Grafia relaxada: 0,7. |
| Ano | 15 | 5 | Igual: máximo. ±1: 0,67. Ausente na oferta: componente sem evidência. |
| Duração | 25 | 10 | Desvio até 15%: máximo; cai linear até 50%; ≥ 50%: zero. Sem duração na oferta ou sem `runtime_minutes`: sem evidência. |
| Idioma | 5 | 5 | Dica de idioma da oferta igual ao idioma original do título ou a um áudio desejado. |
| Coerência | 10 | 10 | Tipo da oferta igual à faceta; grupo da fonte coerente (ex.: grupo de séries para episódio). |
| Episódio | — | 35 | Temporada e episódio existem no título; numeração absoluta casa por `absolute_number` com 0,8. |

Score = 100 × soma(peso × nota) ÷ soma(pesos com evidência). Sem evidência em identidade, ou em ano **e** episódio ao mesmo tempo, o score fica limitado a 79.

**Conflitos duros.** Nunca aprovação automática: `type_mismatch` (filme × série), `year_mismatch` (diferença de 2 anos ou mais, protege homônimos), `duration_over_50_percent`, `episode_not_in_catalog`, `explicit_id_conflict` (ID da oferta aponta para outro título).

**Faixas.** ≥ 95, sem conflito e com folga ≥ 5 pontos sobre o segundo: `matched` automático. 80 a 94, ou folga < 5 entre candidatos ≥ 80, ou conflito com score ≥ 80: `review` com item de revisão. < 80: `unmatched`; os candidatos ficam como evidência, sem item de revisão. Limiares e pesos são constantes versionadas em `matcher_version = "catalog-match-v1"`.

**Determinístico no P0:** todo o casamento. Mesma entrada e mesma versão dão o mesmo resultado; `input_fingerprint` (`HashDomain::CatalogSourceMatchInput`) prova isso. **Depois (P2, IA opcional):** sugestão de desempate dentro do item de revisão, gravada como evidência a mais. A IA nunca aprova sozinha e nunca vê URL.

## 11. Vereditos de comparação

Função pura no modelo de `evaluate` de Lists (`crates/scryer-application/src/lists/evaluate.rs:64`). Esboço da fronteira:

```rust
pub fn compare(unit: &UnitFacts, possession: &PossessionFacts, offers: &[OfferFacts],
               workflow: &WorkflowFacts, policy: &ComparisonPolicy) -> ComparisonVerdict;
```

| Dimensão | Valores | Depende de |
| --- | --- | --- |
| Expectativa | `released`, `unreleased`, `unknown`, `unmonitored` | `titles.monitored`, `episodes.monitored` e `air_date`; filme por `movie_availability_decision` (`crates/scryer-application/src/acquisition/targets.rs:200`) |
| Posse | `present_verified`, `present_unverified`, `absent_confirmed`, `unknown_access` | arquivo primário (`media_files`, `file_episode_map`), estado de análise, disponibilidade do root do título (`titles.root_folder_id`) |
| Qualidade | `satisfies`, `inferior`, `alternate_edition`, `insufficient_facts`, `not_applicable` | cutoff do perfil (`compute_cutoff_unmet_items_for_search`, `crates/scryer-application/src/catalog/workflow/titles.rs:658`) e fatos do arquivo; `alternate_edition` é reservado para o P1 |
| Oferta | `available`, `withdrawn`, `unknown`, `not_matched` | ofertas casadas presentes; `unknown` quando a última tentativa da fonte falhou e o ativo tem mais de 2 intervalos |
| Elegibilidade | `permitted_by_config`, `disallowed`, `review_required` | `acquisition_mode = permitted`, `transport = direct_file`, casamento `matched`, tipo não ao vivo |
| Workflow | `none`, `active` (`review` reservado para o P1) | `wanted_items` em `grabbed`, `pending_releases` ativos, `download_submissions` ativas; o estado exato de cada tabela é fixado na `PSC-26` |

**Regra de segurança.** Root inacessível (ausente, vazio ou ilegível) dá posse `unknown_access`, nunca `absent_confirmed`, mesmo sem registro de arquivo.

**Rótulo derivado (`outcome`)**, primeira regra que vale: `uncertain` (posse `unknown_access`) → `unmonitored` → `unreleased` → `in_workflow` (workflow `active`) → `review` (elegibilidade `review_required` ) → `owned` (presente e `satisfies`) → `owned_other_version` (presente e `inferior`, `alternate_edition` ou `insufficient_facts`) → `missing_eligible` (ausente, `available`, `permitted_by_config`) → `missing_available` (ausente, `available`, sem permissão) → `source_unavailable` (oferta `unknown`) → `missing_no_source` (oferta `withdrawn` ou `not_matched`). Unidade `unreleased` fica fora do denominador de completude.

**Motivos** (`reasons_json`, códigos estáveis): `CATALOG_SOURCE_COMPARE_ROOT_UNAVAILABLE`, `…_FILE_NOT_ANALYZED`, `…_CUTOFF_UNMET`, `…_ACQUISITION_DISABLED`, `…_TRANSPORT_UNSUPPORTED`, `…_MATCH_IN_REVIEW`, `…_ALREADY_IN_WORKFLOW`, `…_SOURCE_STALE`, `…_OFFER_WITHDRAWN`.

**Gatilhos de recálculo** (entram na fila): snapshot ativado (unidades das ofertas novas, mudadas, retiradas e de volta); casamento mudado (unidade antiga e nova); revisão resolvida; eventos `TitleAdded`, `TitleUpdated`, `TitleDeleted`, `TitleRematched`, `MediaFileImported`, `MediaFileDeleted`, `MediaFileUpgraded`, `MediaFileAnalyzed`, `ReleaseGrabbed`, `ImportCompleted`, `DownloadFailed`, lidos por cursor próprio `catalog_sources.comparison` em `event_subscriber_offsets` (`DomainEventRepository::get_subscriber_offset`/`set_subscriber_offset`, `crates/scryer-application/src/ports.rs:6184-6185`). O cursor só é gravado quando avança.

## 12. Códigos, eventos e job

Módulo `crates/scryer-application/src/catalog_sources/refusal.rs`, no formato de `lists/refusal.rs`: `pub const` com linha de documentação, `ALL`, teste de distinção e de prefixo. Recusas usam `AppError::validation_refused` (`crates/scryer-application/src/lib.rs:1363`); fatos (status HTTP, limite, contagem) vão em `validation_refused_with_facts`, nunca na frase. Erro de rede é classificado uma vez, a partir de `OutboundDestinationError` (`crates/scryer-outbound-http/src/lib.rs:1219`) e de `reqwest::Error::is_*`. "Não encontrado" usa `AppError::NotFound`, porque nenhum cliente precisa distinguir casos.

**Recusas (`AppError`):**

- `CATALOG_SOURCE_NAME_REQUIRED` — nome vazio.
- `CATALOG_SOURCE_NAME_TAKEN` — já existe fonte com o nome.
- `CATALOG_SOURCE_LIMIT_REACHED` — limite de 100 fontes.
- `CATALOG_SOURCE_URL_REQUIRED` — fonte de URL sem URL.
- `CATALOG_SOURCE_URL_INVALID` — URL malformada ou sem host.
- `CATALOG_SOURCE_URL_SCHEME_UNSUPPORTED` — esquema diferente de http(s).
- `CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS` — forma `usuário:senha@host`, recusada pelo validador público.
- `CATALOG_SOURCE_DESTINATION_PRIVATE` — host resolve para endereço privado ou local.
- `CATALOG_SOURCE_DESTINATION_BLOCKED` — host resolve para link-local ou metadados de nuvem.
- `CATALOG_SOURCE_DESTINATION_UNRESOLVED` — host não resolve.
- `CATALOG_SOURCE_REDIRECT_INVALID` — redirect sem `Location` ou para destino recusado.
- `CATALOG_SOURCE_REDIRECT_LIMIT_EXCEEDED` — mais de 3 redirects.
- `CATALOG_SOURCE_FETCH_FAILED` — resposta HTTP sem sucesso (status como fato).
- `CATALOG_SOURCE_FETCH_TIMEOUT` — tempo de leitura esgotado.
- `CATALOG_SOURCE_BODY_TOO_LARGE` — corpo acima do limite (limite como fato).
- `CATALOG_SOURCE_TOO_MANY_ENTRIES` — mais de 1 milhão de entradas.
- `CATALOG_SOURCE_LINE_TOO_LONG` — linha acima de 64 KiB.
- `CATALOG_SOURCE_NOT_M3U` — falta o cabeçalho `#EXTM3U` ou o conteúdo é binário.
- `CATALOG_SOURCE_HLS_MANIFEST` — a "lista" é um manifesto HLS (`#EXT-X-*`).
- `CATALOG_SOURCE_TRUNCATED` — o fluxo terminou no meio de uma entrada ou antes do tamanho declarado.
- `CATALOG_SOURCE_EMPTY` — nenhuma entrada aceita; o ativo fica.
- `CATALOG_SOURCE_MASS_WITHDRAWAL` — retiraria mais de 50% sem autorização explícita.
- `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE` — sem chave de cifra, nada é gravado.
- `CATALOG_SOURCE_SYNC_IN_PROGRESS` — já há snapshot pendente para a fonte.
- `CATALOG_SOURCE_SYNC_INTERRUPTED` — motivo gravado em snapshot desfeito após reinício.
- `CATALOG_SOURCE_DISABLED` — sincronização pedida para fonte desativada.
- `CATALOG_SOURCE_ORIGIN_MISMATCH` — upload numa fonte de URL, ou sync por URL numa fonte de upload.
- `CATALOG_SOURCE_UPLOAD_TOO_LARGE` — arquivo acima do limite do upload.
- `CATALOG_SOURCE_INTERVAL_INVALID` — intervalo abaixo do mínimo.
- `CATALOG_SOURCE_NETWORK_POLICY_UNSUPPORTED` — rede privada pedida antes de existir.
- `CATALOG_SOURCE_ACQUISITION_MODE_INVALID` — modo de aquisição desconhecido.
- `CATALOG_SOURCE_DELETE_NOT_CONFIRMED` — confirmação digitada não confere com o nome.
- `CATALOG_SOURCE_PAGE_CURSOR_INVALID` — cursor de página ilegível ou de outra consulta.
- `CATALOG_SOURCE_REVIEW_STALE` — `expectedRevision` diferente da atual.
- `CATALOG_SOURCE_REVIEW_ALREADY_RESOLVED` — item já resolvido com outra decisão.
- `CATALOG_SOURCE_REVIEW_CANDIDATE_INVALID` — título ou episódio escolhido não existe ou é de outra faceta.
- `CATALOG_SOURCE_REVIEW_BATCH_TOO_LARGE` — mais de 100 itens no lote.
- `CATALOG_SOURCE_PLAN_SCOPE_EMPTY` — seleção sem unidades.
- `CATALOG_SOURCE_PLAN_TOO_LARGE` — mais de 2 500 itens.
- `CATALOG_SOURCE_PLAN_STALE` — fingerprint recalculado difere do gravado.
- `CATALOG_SOURCE_PLAN_EXPIRED` — plano passou de 24 h.
- `CATALOG_SOURCE_PLAN_EXECUTION_UNAVAILABLE` — execução não existe no P0.

Faceta desativada reusa `SETTINGS_FACET_DISABLED` via `ensure_facet_enabled` (`general.rs:334`).

**Motivos de rejeição de entrada** (contados em `rejections_json`, não são `AppError`): `CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`, `…_URL_MISSING`, `…_URL_INVALID`, `…_URL_SCHEME_UNSUPPORTED`, `…_TITLE_MISSING`, `…_FIELD_TOO_LONG`, `…_DIRECTIVE_MALFORMED`, `…_DUPLICATE`, `…_KEY_CONFLICT`. Oferta HLS ou DASH é aceita (conta como disponibilidade) e sai inelegível com `…_TRANSPORT_UNSUPPORTED`.

**Motivos de revisão:** `CATALOG_SOURCE_REVIEW_AMBIGUOUS`, `…_REVIEW_CONFLICT`, `…_REVIEW_LOW_CONFIDENCE`, `…_REVIEW_EPISODE_UNKNOWN`.

**Eventos (`DomainEventType`, `crates/scryer-domain/src/lib.rs:5284`).** Payloads sem URL, sem host com credencial e sem texto de erro de terceiros.

| Evento | Payload | Retenção |
| --- | --- | --- |
| `CatalogSourceChanged` | `source_id`, `ConfigurationChangeAction` | `OperationalProjection` |
| `CatalogSourceSnapshotActivated` | `source_id`, `generation`, contagens | `OperationalProjection` |
| `CatalogSourceSyncFailed` | `source_id`, `generation`, código | `UserFacingHistory` |
| `CatalogSourceComparisonUpdated` | quantidade de unidades e contagem por `outcome` alterado | `OperationalProjection` |
| `CatalogSourceReviewResolved` | `review_id`, `source_id`, `resolution` | `UserFacingHistory` |

O espelho é Lists: `ListSyncFinished` é operacional e `ListSyncFailed` é histórico (`crates/scryer-application/src/events/retention.rs:67`, `:83`). Visibilidade em `activity_api.rs`: só quem tem `ManageCatalogSettings`.

**Job.** `JobKey::CatalogSourceSync` (`"catalog_source_sync"`), `JobScheduleKind::Interval`, tick de 15 min com atraso inicial de 5 min, categoria `Maintenance`, como `ListSync` (`definitions.rs:206`, `:497`, `:540`, `:576`, `:590`). Execução: recuperar pendentes → sincronizar até 5 fontes vencidas → casar até 50 000 ofertas `pending` → consumir eventos até 1 000 → recalcular até 20 000 unidades da fila → podar. Fonte com falha gera `JobExecutionOutcome::warning`, como o `ListSync` (`crates/scryer-application/src/jobs/jobs.rs:2257-2268`). Upload não usa o job para ingerir: a mutação ingere e depois dispara o job para casar e comparar.

## 13. Superfície GraphQL do P0

Sem subscription nova: a tela usa `domainEventFeed` e `jobRunEvents`. Paginação por cursor opaco (`first`, `after`), como `indexerErrors` (`crates/scryer-interface-query/src/lib.rs:1208`), porque offset em 500 mil linhas não escala. Toda operação exige `ManageCatalogSettings`: consultas e ações comuns por `require_app_permission`; criar, alterar, apagar fonte e mudar `acquisitionMode` por `require_config_app_permission` (step-up), como `post_processing.rs:78` (`crates/scryer-interface-acquisition/src/post_processing.rs:78`). URL nunca sai: só `url: SecretValue { stored }` e `displayHost`.

**Queries**

| Operação | Entrada | Saída |
| --- | --- | --- |
| `catalogSources` | — | `[CatalogSource]` (no máximo 100): configuração, `activeSnapshot`, `lastAttempt { status, reasonCode, startedAt }` |
| `catalogSource` | `id` | `CatalogSource` |
| `catalogSourceSnapshots` | `sourceId`, `first` (20, máx. 100), `after` | página de snapshots com contagens e `rejections` por código |
| `catalogOffers` | `sourceId`, `filter { matchStatus, kind, withdrawn, titlePrefix }`, `orderBy (TITLE, KEY)`, `first` (100, máx. 200), `after` | página de ofertas: `displayTitle`, ano, temporada, episódio, `qualityTier`, `transport`, `matchStatus`, `matchedTitle { id, name }`, `withdrawn` |
| `catalogOfferCandidates` | `offerId` | até 5 candidatos com componentes e conflitos |
| `catalogComparisons` | `filter { outcome, facet, libraryId, titleId }`, `first` (100, máx. 200), `after` | página de vereditos com as seis dimensões, `outcome`, motivos e `bestOffer` |
| `catalogComparisonSummary` | `filter { facet, libraryId }` | contagem por `outcome` (`GROUP BY`), só quando pedida |
| `catalogReviewItems` | `filter { status, sourceId, reason }`, `first` (50, máx. 100), `after` | itens com oferta, candidatos e `revision` |
| `catalogAcquisitionPlans` | `first` (20, máx. 100), `after` | planos |
| `catalogAcquisitionPlan` | `id`, `itemsFirst` (100, máx. 500), `itemsAfter` | plano e página de itens |

**Mutations**

| Operação | Entrada | Saída |
| --- | --- | --- |
| `createCatalogSource` | `name`, `origin`, `url?`, `syncIntervalSeconds?`, `enabled?` | `CatalogSource` |
| `updateCatalogSource` | `id`, campos opcionais; `url` omitida mantém a gravada | `CatalogSource` |
| `setCatalogSourceAcquisitionMode` | `id`, `mode` | `CatalogSource` |
| `deleteCatalogSource` | `id`, `confirmation` (nome digitado) | `Boolean` |
| `syncCatalogSource` | `id`, `allowMassWithdrawal = false` | `jobRunId` |
| `uploadCatalogSourceFile` | `id`, `file: Upload`, `allowMassWithdrawal = false` | resumo do snapshot |
| `resolveCatalogReviewItem` | `id`, `expectedRevision`, `resolution`, `titleId?`, `episodeId?` | item |
| `resolveCatalogReviewItems` | até 100 entradas iguais à anterior | resultado por item, com código em cada falha |
| `reopenCatalogReviewItem` | `id`, `expectedRevision` | item |
| `createCatalogAcquisitionPlan` | `scope { sourceIds?, titleIds?, outcomes? }` | plano com fingerprint |
| `revalidateCatalogAcquisitionPlan` | `id` | plano (`draft` ou `stale`) |
| `discardCatalogAcquisitionPlan` | `id` | plano |

O upload usa o escalar `Upload` como o restore de backup (`crates/scryer-interface-system/src/backup.rs:6`, leitura por `into_read()` em `:857`), sob o limite de 64 MiB da rota `/graphql` (`crates/scryer/src/middleware.rs:57`). Isso cobre listas de cerca de 200 mil entradas [I]; lista maior usa URL. O arquivo temporário é do `async-graphql`; o PrimeScryer não cria nem apaga arquivo.

## 14. Fronteiras entre crates

| Camada | Conteúdo | Arquivos novos |
| --- | --- | --- |
| `primescryer-m3u` | Lexer de linhas com limites; diretivas `#EXTM3U`, `#EXTINF` e atributos; detecção de `#EXT-X-*`; forma da URL (Xtream, extensão, esquema); tipo `SecretUrl` com `Debug` redigido. Sem banco, rede, relógio nem hash. | `crates/primescryer-m3u/Cargo.toml`, `src/lib.rs`, `src/lexer.rs`, `src/directive.rs`, `src/url_shape.rs`, `src/secret_url.rs`, `src/limits.rs`, `tests/` |
| `scryer-domain` | Tipos e enums com `as_str`/`parse`: fonte, snapshot, oferta, versão, casamento, dimensões, revisão, plano; dados dos eventos | `crates/scryer-domain/src/catalog_sources.rs` |
| `scryer-application` | Portas, adaptador M3U, busca HTTP em streaming, ingestão e diff, chave, normalização (usa `scryer-release-parser`), casamento, comparador puro, revisão, plano, job, recusas | `crates/scryer-application/src/catalog_sources/{mod,ports,refusal,null_repositories,adapter,fetch,normalize,offer_key,ingest,matching,compare,review,plan,runtime,public}.rs` + testes `*_tests.rs` |
| `scryer-infrastructure-library` | Store SQL dos dois motores; leitura estreita de tabelas do upstream (episódios por tupla, posse, workflow) | `crates/scryer-infrastructure-library/src/media/catalog_sources/{mod,sources,snapshots,offers,matches,comparisons,reviews,plans,library_reader,tests}.rs` |
| `scryer-infrastructure-datastore` | Trilha `ps` (PSC-17) | `src/ps_migrations/{mod,sqlite,postgres,tests}.rs`; SQL em `crates/scryer/src/db/primescryer/` |
| HTTP de saída | Reuso de `prepare_untrusted_public_http_target` (`crates/scryer-outbound-http/src/lib.rs:1316`) e do padrão de redirect revalidado (`crates/scryer-application/src/plugins/runtime/http.rs:68`). Nada novo na crate. | — |
| GraphQL | Queries, mutations, tipos e mappers | `crates/scryer-interface-query/src/catalog_sources.rs`, `crates/scryer-interface/src/mutation/catalog_sources.rs`, `crates/scryer-interface-media-types/src/types/catalog_sources.rs`, `crates/scryer-interface-media/src/mappers/catalog_sources.rs` |

**Porta do adaptador (esboço).** Comporta o Xtream do P1 sem mudar tabela:

```rust
#[async_trait] pub trait CatalogSourceAdapter: Send + Sync {
    fn adapter(&self) -> CatalogSourceAdapterKind;
    async fn open(&self, input: CatalogSourceInput) -> AppResult<Box<dyn CatalogEntryStream>>;
}
#[async_trait] pub trait CatalogEntryStream: Send {
    async fn next_batch(&mut self, max: usize) -> AppResult<Option<Vec<CatalogEntry>>>;
    fn counters(&self) -> &EntryCounters;
}
```

`CatalogEntry` é neutro de formato: tipo, `provider_item`, título, ano, temporada, episódio, grupo, atributos, duração, `SecretUrl`, transporte.

**Pontos em arquivos existentes** (todos de dono único durante a tarefa indicada):

| Arquivo | Ponto | Mudança | Tarefa |
| --- | --- | --- | --- |
| `Cargo.toml` (raiz) e `Cargo.lock` | `members`, linhas 2-44 | `crates/primescryer-m3u` | PSC-24 |
| `crates/scryer-application/Cargo.toml` | `[dependencies]`, `:32` | `primescryer-m3u` | PSC-24 |
| `crates/scryer-domain/src/lib.rs` | `:9`, `:13` | `pub mod catalog_sources; pub use catalog_sources::*;` | PSC-24 |
| `crates/scryer-application/src/lib.rs` | `:119` | `pub mod catalog_sources;` | PSC-24 |
| `crates/scryer-application/src/helpers.rs` | `HashDomain` `:351-404`, `as_str` `:407` | `CatalogSourceOfferKey`, `…OfferContent`, `…SnapshotContent`, `…MatchInput`, `…ComparisonInput`, `…Plan` | PSC-24 |
| `crates/scryer-application/src/url_redaction.rs` | `CREDENTIAL_PARAMETER_NAMES` `:21-32` | `username`; função para segmentos de caminho Xtream | PSC-24 |
| `crates/scryer-domain/src/lib.rs` | `DomainEventType` `:5284`, `as_str`, `parse`, `DomainEventPayload` `:6503`, `event_type` `:6581` | 5 variantes | PSC-25 |
| `crates/scryer-application/src/events/retention.rs` | `:13-91` | classes das 5 variantes | PSC-25 |
| `crates/scryer-application/src/events/activity_api.rs` | `:428-431` | visibilidade | PSC-25 |
| `crates/scryer-application/src/jobs/definitions.rs` | `JobKey` `:172` e os `match` (`:265`, `:306`, `:348`, `:419`, `:469`, `:497`, `:540`, `:576`, `:590`) | `CatalogSourceSync` | PSC-25 |
| `crates/scryer-application/src/jobs/jobs.rs` | `scheduled_tick_has_work` `:1375-1400`; `execute_job_body` `:1969` | braços novos | PSC-25 |
| `crates/scryer-application/src/acquisition/workflow/task_runner.rs` | `:6835`, `:7288` | agendamento como `ListSync` | PSC-25 |
| `crates/scryer-application/src/services/bundles.rs` | `:259`, `:301`, `:506` | `AppCatalogSourceServices` | PSC-25 |
| `crates/scryer-application/src/services/builder.rs` | `:709` | `with_catalog_source_store` | PSC-25 |
| `crates/scryer-interface-media-types/src/types/jobs.rs` | `JobKeyValue` `:8` | valor novo | PSC-25 |
| `crates/scryer-interface-media-types/src/types/schema_values.rs` | `:784`, `:1000`, `:1076` | 5 valores | PSC-25 |
| `crates/scryer-infrastructure-library/src/media/mod.rs` | `:7` | `pub mod catalog_sources;` | PSC-25 |
| `crates/scryer-infrastructure-runtime/src/assembly.rs` | `:1776`, `:1911` | `.with_catalog_source_store(…)` | PSC-25 |
| `crates/scryer-infrastructure-datastore/src/lib.rs` | `:3` | `pub mod ps_migrations;` | PSC-17 p2 |
| `crates/scryer-infrastructure-datastore/src/sqlite/services.rs` | após `:276-285` | chamada da trilha `ps` | PSC-17 p2 |
| `crates/scryer-infrastructure-datastore/src/postgres/services.rs` | após `:83-91` | chamada da trilha `ps` | PSC-17 p2 |
| `crates/scryer-application/src/security/backup_bundle.rs` | `BACKUP_TABLE_CATALOG` após `:402-405`; `validate_restore_manifest_table_set` `:1532-1567` | bloco `ps_*`; tolerar `ps_*` ausente em bundle antigo | PSC-17 p2 |
| `crates/scryer-interface-query/src/lib.rs` | `:24`, `QueryRoot` `:1071-1085` | `catalog_sources::CatalogSourceQueries` | PSC-28 |
| `crates/scryer-interface/src/mutation/mod.rs` | `:8`, `MutationRoot` `:29-56` | `catalog_sources::CatalogSourceMutations` | PSC-28 |
| `crates/scryer-interface-media-types/src/types/mod.rs` | `:10`, `:35` | módulo de tipos | PSC-28 |
| `crates/scryer-interface-media/src/mappers/mod.rs` | `:42`, `:54` | módulo de mappers | PSC-28 |
| `api/graphql/schema.graphql` | gerado | regenerado uma vez | PSC-28 |
| `apps/scryer-web/lib/graphql/queries.ts`, `mutations.ts`, `lib/utils/routing.ts`, `components/root/types.ts`, `root-sidebar.tsx`, `root-page-shell.tsx`, 14 locales | — | telas | PSC-29 |
| `crates/scryer/tests/integration_graphql.rs` | `:50` | `mod catalog_sources;` | PSC-30 |

## 15. Plano de corte em tarefas

Regra: duas tarefas simultâneas nunca tocam o mesmo arquivo. `PSC-24` cria os módulos `catalog_sources` da aplicação com todos os submódulos declarados (arquivos vazios onde outra tarefa vai trabalhar), `ports.rs`, `null_repositories.rs` e `refusal.rs` completos a partir deste documento. `PSC-25` faz o mesmo com o store. Depois disso cada tarefa só edita os próprios arquivos. Mudança de porta ou de código passa pelo coordenador.

| Tarefa | Pode tocar | Depende de | O CI precisa provar |
| --- | --- | --- | --- |
| **PSC-17 p2** — trilha `ps` | `ps_migrations/*`, `crates/scryer/src/db/primescryer/{sqlite,postgres}/0001_catalog_sources.sql`, `datastore/src/lib.rs`, os dois `services.rs`, `backup_bundle.rs` | PSC-16 aprovado | Instalação nova, upgrade vindo do Scryer, upgrade N→N+1, convivência com migration nova do upstream, ledger adulterado, imutabilidade, guardas estáticas (só `ps_*`, PK com `NOT NULL`), catálogo de backup cobre `ps_*`, restore de bundle sem `ps_*`. Em paralelo com PSC-24. |
| **PSC-24** — ingestão M3U | `crates/primescryer-m3u/**`, `Cargo.toml` raiz, `Cargo.lock`, `scryer-application/Cargo.toml`, `scryer-domain/src/catalog_sources.rs`, `domain/lib.rs:9,13`, `application/lib.rs:119`, `helpers.rs`, `url_redaction.rs`, `catalog_sources/{mod,ports,refusal,null_repositories,adapter,fetch,normalize,offer_key}.rs` e stubs | PSC-16 | Parser: limites, HLS recusado, ao vivo classificado, Xtream sem credencial na chave, contagens lidas = aceitas + rejeitadas; testes de propriedade com entrada arbitrária sem pânico; memória limitada na fixture grande do PSC-18; SSRF (privado, loopback, link-local, redirect fora) com código; nenhuma credencial da fixture em `Debug`, log ou erro; recusas distintas e com prefixo. |
| **PSC-25** — snapshots e diff | `catalog_sources/{ingest,runtime,public}.rs`, store `media/catalog_sources/{mod,sources,snapshots,offers,tests}.rs` e stubs, `media/mod.rs`, `assembly.rs`, `bundles.rs`, `builder.rs`, `definitions.rs`, `jobs.rs`, `task_runner.rs`, `domain/lib.rs` (eventos), `retention.rs`, `activity_api.rs`, `types/jobs.rs`, `schema_values.rs` | PSC-17 p2, PSC-24 | Segunda ingestão igual: 0 escritas de oferta, 0 snapshots, 0 eventos; falha, truncamento e reinício mantêm o ativo e desfazem a geração; troca atômica; retirada nunca apaga título; vazio e retirada em massa recusados; tick ocioso sem escrita; os dois motores (PostgreSQL quando o CI tiver). |
| **PSC-26** — casamento e comparador | `catalog_sources/{matching,compare}.rs` e testes, store `{matches,comparisons,library_reader}.rs` | PSC-25 (o núcleo puro pode começar após PSC-24) | Um teste por rótulo: possuído, outra versão, faltante, não lançado, em andamento, revisão, oferta não autorizada, root indisponível = `uncertain`; homônimos de anos diferentes sem casamento; determinismo pelo `input_fingerprint`; sem consulta por item (contagem de consultas por lote). |
| **PSC-27** — revisão | `catalog_sources/review.rs` e testes, store `reviews.rs` | PSC-26 | Resolução idempotente; `revision` diferente recusa; decisão sobrevive a versão nova e a oferta que sai e volta; evidência bruta (versões, candidatos) intacta. |
| **PSC-28** — GraphQL | 4 arquivos de interface novos, roots, `types/mod.rs`, `mappers/mod.rs`, `schema.graphql`, `catalog_sources/plan.rs` e store `plans.rs` | PSC-25, PSC-26, PSC-27 | Paginação por cursor com limite; permissão negada sem `ManageCatalogSettings`; `extensions.reason` nas recusas; URL nunca na resposta (varredura da resposta pela senha da fixture); plano fica `stale` após snapshot novo. `schema.graphql` gerado no CI, não à mão. |
| **PSC-29** — telas | arquivos do web da tabela da seção 14, `lib/utils/catalog-source-error-message.ts`, 14 locales | PSC-28 | `npm run check:i18n`, `locale-coverage.test.ts`, `document-validity.test.ts` e testes do web no CI; tradução por código. |
| **PSC-30** — E2E | `crates/scryer/tests/integration_graphql/catalog_sources.rs`, `integration_graphql.rs:50` | todas | Fluxo completo com 20 a 50 mil ofertas: tempo e pico de memória registrados; 0 ocorrências de credencial em logs, eventos e respostas; reimportação idempotente; paridade SQLite e PostgreSQL. |

`PSC-17 p2` e `PSC-24` rodam juntos. `PSC-26` pode começar o núcleo puro enquanto `PSC-25` termina, desde que não toque arquivos de `PSC-25`. O resto é sequencial. Testes que exigem PostgreSQL real dependem de o CI do fork subir PostgreSQL (`.github/` é do dono).

## 16. Respostas às perguntas do PSC-17

1. **Recusa em `ValidateOnly`:** reusar `DATASTORE_DATABASE_MIGRATION_CHECK_FAILED`, com o fato `migration_track = "primescryer"` em extensão própria. A condição é a mesma para o cliente; o fato distingue a trilha sem código novo de API.
2. **FK para tabelas do upstream:** nenhuma. IDs do upstream como `TEXT` simples; consistência por eventos e varredura de órfãos. FKs só entre `ps_*`. Regra extra: a trilha `ps` nunca reconstrói uma tabela-pai `ps_*` sem tratar as filhas, e não usa `CHECK` em enumeração aberta.
3. **Backup:** todas as tabelas `ps_catalog_*` como `Export`; `ps_schema_migrations` como `Ignore`. Achado novo: `validate_restore_manifest_table_set` (`backup_bundle.rs:1532-1567`) só tolera tabela ausente por número de migration do upstream. Um bundle tirado antes da trilha `ps` falharia no restore. `PSC-17 p2` acrescenta a regra "tabela `ps_*` ausente no bundle é aceita".
4. **Dono único:** `PSC-17 p2` é dono de `ps_migrations/`, de `crates/scryer/src/db/primescryer/`, da linha em `datastore/src/lib.rs`, das duas chamadas em `services.rs` e do bloco `ps_*` em `BACKUP_TABLE_CATALOG` (com a regra de restore). Depois do merge, a próxima migration `ps` e a entrada de backup correspondente pertencem à tarefa que o coordenador indicar, uma por vez.

## 17. Decisões do dono

| # | Decisão | Alternativas | Recomendação |
| --- | --- | --- | --- |
| D1 | FK das tabelas `ps_*` para `titles`, `episodes`, `libraries` | (a) Sem FK, consistência por eventos e varredura de órfãos; (b) `ON DELETE CASCADE`; (c) FK sem ação | (a). (b) apaga dados do fork em silêncio numa reconstrução do upstream; (c) faz a exclusão de título do upstream falhar. |
| D2 | Poda de linhas `ps_*` (só banco, nenhum arquivo) | (a) Ativo + 20 snapshots por fonte; versões fechadas além deles; ofertas retiradas e itens `superseded` após `history_retention_days`; decisões `resolved` para sempre; (b) guardar tudo | (a). Volume limitado e auditoria das decisões preservada. |
| D3 | Apagar uma fonte | (a) Exclusão em cascata das linhas `ps_*` da fonte, com confirmação digitada; (b) arquivar e esconder | (a) no P0, com prévia das contagens. Nenhum título, arquivo ou linha do upstream é tocado. |
| D4 | Esquema da chave de oferta | (a) Hierarquia da seção 9 (id do provedor, `tvg-id`, identidade normalizada, ordinal); (b) só identidade normalizada | (a). Ela é estável para Xtream e mantém as ofertas na troca M3U → Xtream. Mudar o esquema depois troca a identidade de todas as ofertas. |

Notas antidistração: nenhuma tarefa fora do escopo foi aberta. Observado e não tratado: `read_body_bounded` junta o corpo inteiro em memória, então não serve para a ingestão em streaming (registrado na seção 7).
