# PrimeScryer — Modelo de domínio do P0

- **Versão 2**, 2026-12-18. Substitui a versão 1 (commit `b1a024c05`) depois da revisão independente e do achado da `PSC-17` parte 2. O que mudou e por quê está na [seção 23](#23-histórico-de-revisão).
- **Base:** commit `dcfbc6c72` (Scryer 0.23.3). **Tarefa:** `PSC-16`. Nada aqui vira migration antes da aprovação do dono.
- **Corte:** fonte de catálogo M3U → snapshot → ofertas → casamento com o acervo → comparação → revisão → plano de aquisição em dry-run. O P0 termina no dry-run: nenhum download é iniciado.
- **Documentos irmãos:** [PRD.md](PRD.md), [PIPELINES.md](PIPELINES.md), [ROADMAP.md](ROADMAP.md) (branch `PSC-19`) e as ADRs em [adr/](adr/).
- **Evidência:** todo `caminho:linha` foi conferido no commit base. **[I]** marca inferência. **[decisão do dono]** marca o que está listado na [seção 22](#22-decisões-do-dono).

## 1. Regras fixas do P0

1. Crescer por adição. Nenhuma tabela do upstream muda. Tabelas novas têm prefixo `ps_` e ficam na trilha de migrations do fork ([ADR 0001](adr/0001-crescer-por-adicao-e-trilha-ps.md)).
2. Área `catalog_sources`: job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`, eventos `CatalogSource*`. `JobKey::SourceImport` já existe e é outra coisa (`crates/scryer-application/src/jobs/definitions.rs:208`).
3. Metadados só pelo SMG. O casamento do P0 usa só o catálogo local.
4. Fontes do P0: URL pública e upload. Xtream (`player_api`) é P1 e entra pela mesma porta, sem mudar tabelas.
5. Segredo: negar por padrão. Só campos estruturados permitidos saem para log, evento, erro, fingerprint ou GraphQL ([seção 16](#16-segredos-e-observabilidade)).
6. Canal ao vivo nunca vira oferta. HLS e DASH nunca são elegíveis.
7. Comparador é função pura por dimensões. Plano em dry-run tem fingerprint e fica obsoleto quando a entrada muda.
8. Permissão: `AppPermission::ManageCatalogSettings` (`crates/scryer-domain/src/lib.rs:448`).
9. Parser M3U na crate pura `primescryer-m3u`, sem banco nem rede.
10. Uma sincronização por fonte de cada vez, por um único ponto de entrada ([seção 8](#8-protocolo-de-sincronização)).

## 2. Glossário

| Termo | Significado | Onde |
| --- | --- | --- |
| Obra | Filme, série ou anime | `titles` (reuso, só leitura) |
| Unidade | O que se possui ou falta: o filme, ou um episódio | `unit_id` = `titles.id` (filme) ou `episodes.id`; `unit_kind` = `movie` ou `episode` |
| Instância física | Um arquivo no disco | `media_files` + `file_episode_map` (reuso) |
| Versão (de mídia) | Edição ou qualidade de uma unidade | fora do P0 |
| Fonte | Catálogo externo configurado pelo operador | `ps_catalog_sources` |
| Geração | Número monotônico por fonte; cada snapshot tem uma | `ps_catalog_sources.last_generation` |
| Snapshot | Uma leitura validada da fonte que mudou algo | `ps_catalog_source_snapshots` |
| Oferta lógica | Identidade estável de um item VOD na fonte: `(fonte, offer_key)` | chave, não linha |
| Oferta | Um período de presença de uma oferta lógica, com identidade e entrada de casamento imutáveis | `ps_catalog_offers` |
| Variante | Uma entrada concreta da lista para a mesma oferta (qualidade, idioma, servidor), com vigência própria | `ps_catalog_offer_variants` |
| Casamento | Ligação de uma oferta a uma obra ou unidade, com score e evidência | `ps_catalog_offers.match_*` + `ps_catalog_offer_candidates` |
| Veredito | Dimensões de uma unidade e o rótulo derivado | `ps_catalog_comparisons` |
| Item de revisão | Caso que pede decisão humana; a decisão resolvida é imutável | `ps_catalog_review_items` |
| Plano de aquisição | Seleção com fingerprint, sem execução | `ps_catalog_acquisition_plans` + `_items` |
| Posse da sincronização | Token e validade (lease) gravados no snapshot pendente | `owner_token`, `lease_expires_at` |
| Finalização | Passo em lotes depois da ativação que enfileira o que mudou | `finalize_*` no snapshot |

## 3. Convenções de schema

- **IDs** `TEXT` com UUID gerado pela aplicação. Gerações são inteiros por fonte.
- **Datas.** SQLite: `TEXT` UTC de largura fixa `YYYY-MM-DDTHH:MM:SS.sssZ`, o formato de `strftime('%Y-%m-%dT%H:%M:%fZ')` já usado no baseline (`crates/scryer/src/db/baselines/0341_baseline.sql:2550`). A camada de escrita sempre grava três casas decimais, então a ordem de texto é a ordem do tempo. PostgreSQL: `timestamp with time zone`.
- **Inteiros.** Gerações, revisões, contagens e bytes: `INTEGER` (64 bits) no SQLite e `bigint` no PostgreSQL. Valores pequenos (ano, temporada, episódio, score, posição, duração): `integer` no PostgreSQL, com `CHECK` de faixa nos dois motores.
- **Ordenação de texto.** Toda coluna de texto usada em `ORDER BY`, cursor ou busca por prefixo tem `COLLATE "C"` no PostgreSQL, que compara bytes como o SQLite. Busca por prefixo é intervalo `col >= :p AND col < :p_next`, com `:p_next` calculado na aplicação.
- **PK:** toda coluna de PK tem `NOT NULL` explícito (`crates/scryer-infrastructure-datastore/src/migrations/key_constraints.rs:11-16`).
- **Sem `CHECK` em enumeração aberta.** Mudar `CHECK` no SQLite exige reconstruir a tabela, e reconstruir pai com `foreign_keys` ligado apaga as filhas (`crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262` não desliga). `CHECK` só em conjunto fechado, faixa numérica e coerência entre colunas.
- **Sem FK para o upstream** **[decisão do dono D1]**. `title_id`, `unit_id`, `library_id` e `root_folder_id` são `TEXT` simples. A consistência vem da [seção 13](#13-referências-ao-upstream).
- **FK só entre tabelas `ps_*`**, com `CASCADE` ou `SET NULL`.
- **Nenhum ciclo de FK entre tabelas exportadas no backup.** O ordenador do backup recusa ciclo (`crates/scryer-infrastructure-runtime/src/sqlite_backup.rs:427`). Por isso o ponteiro do snapshot ativo não tem FK, e nenhuma tabela tem autorreferência por FK.
- **Predicados de estado em SQL são literais.** O código escolhe o texto da consulta a partir de um enum fechado (`status = 'open'`), nunca liga o estado como parâmetro. O SQLite só usa índice parcial quando o predicado da consulta repete o literal do índice. Datas, chaves e cursores são parâmetros.
- **Invariantes da camada de escrita** (enumerações abertas, sem `CHECK`): `origin = 'url'` exige `url_encrypted`; `origin = 'upload'` proíbe; `status = 'resolved'` exige `resolution`; `lifecycle_state = 'deleting'` exige `enabled = 0` e ponteiro ativo nulo. Testes de store provam cada uma nos dois motores.

## 4. Tabelas do P0

```mermaid
erDiagram
  ps_catalog_sources ||--o{ ps_catalog_source_snapshots : gera
  ps_catalog_sources ||--o{ ps_catalog_offers : oferece
  ps_catalog_offers ||--o{ ps_catalog_offer_variants : variantes
  ps_catalog_offers ||--o{ ps_catalog_offer_candidates : candidatos
  ps_catalog_offers |o--o{ ps_catalog_comparisons : "melhor oferta"
  ps_catalog_sources ||--o{ ps_catalog_review_items : revisões
  ps_catalog_acquisition_plans ||--o{ ps_catalog_acquisition_plan_items : itens
  ps_catalog_offers |o--o{ ps_catalog_acquisition_plan_items : oferta
  ps_catalog_offer_variants |o--o{ ps_catalog_acquisition_plan_items : variante
```

| Tabela | Propósito | Limite de leitura | Retenção | Backup |
| --- | --- | --- | --- | --- |
| `ps_catalog_sources` | Configuração, ponteiro ativo, último resultado | ≤ 100 fontes, lidas inteiras | até exclusão | Export |
| `ps_catalog_source_snapshots` | Uma sincronização que escreveu algo | página 20, máx. 100 | ativo + 20 terminais por fonte | Export |
| `ps_catalog_offers` | Presença e identidade imutável de uma oferta; casamento | página 100, máx. 200 | retirada há mais de `history_retention_days`, sem referência protegida | Export |
| `ps_catalog_offer_variants` | Entradas concretas, com vigência e URL cifrada | ≤ 64 por oferta | fechada há mais de `history_retention_days`, sem referência protegida | Export |
| `ps_catalog_offer_candidates` | Até 5 candidatos do último casamento | ≤ 5 por oferta | substituídos a cada casamento | Export |
| `ps_catalog_comparisons` | Veredito por unidade com oferta casada | página 100, máx. 200 | projeção; sai quando não há oferta | Export |
| `ps_catalog_comparison_queue` | Unidades sujas, com revisão de sujeira | lote 1 000 | transitória | Export |
| `ps_catalog_review_items` | Revisão e decisão, com evidência | página 50, máx. 100 | decisões para sempre; `superseded` após retenção | Export |
| `ps_catalog_acquisition_plans` | Plano em dry-run | página 20, máx. 100 | terminal após retenção | Export |
| `ps_catalog_acquisition_plan_items` | Itens do plano, com evidência | página 100, máx. 500; ≤ 2 500 por plano | com o plano | Export |
| `ps_catalog_job_state` | Cursores de varredura e estado de roots | por chave | sobrescrito | ResetOnRestore |

`ps_catalog_job_state` é `ResetOnRestore`: depois de um restore, as varreduras recomeçam e o cursor de eventos é tratado como lacuna ([seção 13](#13-referências-ao-upstream)). O ledger `ps_schema_migrations` é `Ignore`. O grafo de FKs não tem ciclo: `ps_catalog_sources` não aponta para ninguém.

## 5. DDL — SQLite (`crates/scryer/src/db/primescryer/sqlite/0001_catalog_sources.sql`)

Os comentários `-- serve`/`-- serves` dizem qual consulta cada índice atende. O DDL do PostgreSQL (seção 6) tem os mesmos índices.

```sql
-- No foreign key reaches an upstream table and no foreign key cycle exists
-- among these exported tables. Open enumerations carry no CHECK.
CREATE TABLE ps_catalog_sources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    adapter TEXT NOT NULL,
    origin TEXT NOT NULL,
    url_encrypted TEXT,
    display_host TEXT,
    url_revision INTEGER NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    settings_revision INTEGER NOT NULL DEFAULT 0 CHECK (settings_revision >= 0),
    requeued_settings_revision INTEGER NOT NULL DEFAULT 0,
    lifecycle_state TEXT NOT NULL DEFAULT 'active',
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy TEXT NOT NULL DEFAULT 'public_only',
    acquisition_mode TEXT NOT NULL DEFAULT 'disabled',
    sync_interval_seconds INTEGER NOT NULL DEFAULT 86400
        CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at TEXT,
    last_attempt_at TEXT,
    last_attempt_outcome TEXT,
    last_attempt_reason TEXT,
    http_etag TEXT,
    http_last_modified TEXT,
    validators_url_revision INTEGER,
    last_generation INTEGER NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    active_snapshot_id TEXT,
    active_generation INTEGER,
    created_by_user_id TEXT,
    deletion_requested_at TEXT,
    deletion_requested_by_user_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK ((active_snapshot_id IS NULL) = (active_generation IS NULL)),
    CHECK (active_generation IS NULL OR active_generation BETWEEN 1 AND last_generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
-- serve: due sources on each tick
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND lifecycle_state = 'active' AND next_sync_at IS NOT NULL;
CREATE INDEX ps_idx_catalog_sources_deleting ON ps_catalog_sources (id) WHERE lifecycle_state = 'deleting';  -- serves: purge of sources being deleted

CREATE TABLE ps_catalog_source_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    trigger_source TEXT NOT NULL,
    status TEXT NOT NULL,
    failure_reason TEXT,
    owner_token TEXT,
    lease_expires_at TEXT,
    base_generation INTEGER,
    config_revision INTEGER NOT NULL,
    entries_read INTEGER NOT NULL DEFAULT 0,
    entries_accepted INTEGER NOT NULL DEFAULT 0,
    entries_rejected INTEGER NOT NULL DEFAULT 0,
    rejections_json TEXT NOT NULL DEFAULT '{}',
    offers_new INTEGER NOT NULL DEFAULT 0,
    offers_returned INTEGER NOT NULL DEFAULT 0,
    offers_reidentified INTEGER NOT NULL DEFAULT 0,
    offers_withdrawn INTEGER NOT NULL DEFAULT 0,
    variants_opened INTEGER NOT NULL DEFAULT 0,
    variants_closed INTEGER NOT NULL DEFAULT 0,
    bytes_read INTEGER NOT NULL DEFAULT 0,
    content_fingerprint TEXT,
    job_run_id TEXT,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    activated_at TEXT,
    superseded_at TEXT,
    finalize_phase TEXT,
    finalize_cursor TEXT,
    finalized_at TEXT,
    CHECK (entries_read = entries_accepted + entries_rejected),
    CHECK ((owner_token IS NULL) = (lease_expires_at IS NULL)),
    UNIQUE (source_id, generation)
);
-- one sync owner per source; also blocks a new claim while a discard runs
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_open
    ON ps_catalog_source_snapshots (source_id) WHERE status IN ('pending', 'discarding');
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_active
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'active';
-- serve: recovery of expired leases
CREATE INDEX ps_idx_catalog_source_snapshots_lease
    ON ps_catalog_source_snapshots (lease_expires_at, id) WHERE status IN ('pending', 'discarding');
-- serve: finalization still to run
CREATE INDEX ps_idx_catalog_source_snapshots_unfinalized
    ON ps_catalog_source_snapshots (activated_at, id)
    WHERE activated_at IS NOT NULL AND finalized_at IS NULL;

CREATE TABLE ps_catalog_offers (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL,
    key_scheme TEXT NOT NULL,
    key_version INTEGER NOT NULL CHECK (key_version >= 1),
    kind TEXT NOT NULL,
    provider_public_id TEXT,
    display_title TEXT NOT NULL,
    match_key TEXT NOT NULL,
    year INTEGER CHECK (year BETWEEN 1870 AND 2200),
    season_number INTEGER CHECK (season_number BETWEEN 0 AND 10000),
    episode_number INTEGER CHECK (episode_number BETWEEN 0 AND 100000),
    episode_end INTEGER CHECK (episode_end BETWEEN 0 AND 100000),
    absolute_number INTEGER CHECK (absolute_number BETWEEN 0 AND 100000),
    match_input_fingerprint TEXT NOT NULL,
    first_seen_generation INTEGER NOT NULL CHECK (first_seen_generation >= 1),
    withdrawn_generation INTEGER,
    withdrawn_at TEXT,
    identity_conflict INTEGER NOT NULL DEFAULT 0 CHECK (identity_conflict IN (0, 1)),
    match_status TEXT NOT NULL DEFAULT 'pending',
    match_revision INTEGER NOT NULL DEFAULT 0,
    match_origin TEXT,
    matched_title_id TEXT,
    matched_unit_id TEXT,
    matched_unit_kind TEXT,
    match_score INTEGER CHECK (match_score BETWEEN 0 AND 100),
    matcher_version TEXT,
    matched_at TEXT,
    CHECK (withdrawn_generation IS NULL OR withdrawn_generation > first_seen_generation),
    CHECK ((withdrawn_generation IS NULL) = (withdrawn_at IS NULL)),
    CHECK (episode_end IS NULL OR (episode_number IS NOT NULL AND episode_end > episode_number)),
    CHECK ((matched_unit_id IS NULL) = (matched_unit_kind IS NULL)),
    CHECK (matched_unit_id IS NULL OR matched_title_id IS NOT NULL),
    UNIQUE (id, source_id),
    UNIQUE (source_id, offer_key, first_seen_generation)
);
-- at most one live row per logical offer; staging withdraws the old row first
CREATE UNIQUE INDEX ps_idx_catalog_offers_live
    ON ps_catalog_offers (source_id, offer_key) WHERE withdrawn_generation IS NULL;
-- serve: listing by title and title prefix (presence filtered in the index)
CREATE INDEX ps_idx_catalog_offers_by_title ON ps_catalog_offers
    (source_id, match_key, id, first_seen_generation, withdrawn_generation);
-- serve: listing filtered by match status
CREATE INDEX ps_idx_catalog_offers_by_status ON ps_catalog_offers
    (source_id, match_status, match_key, id, first_seen_generation, withdrawn_generation);
-- serve: listing filtered by kind
CREATE INDEX ps_idx_catalog_offers_by_kind ON ps_catalog_offers
    (source_id, kind, match_key, id, first_seen_generation, withdrawn_generation);
-- serve: withdrawn listing, finalization and discard of withdrawals
CREATE INDEX ps_idx_catalog_offers_withdrawn ON ps_catalog_offers
    (source_id, withdrawn_generation, id) WHERE withdrawn_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_first_seen ON ps_catalog_offers (source_id, first_seen_generation, id);  -- serves: finalization and discard of new rows
-- serve: matcher work and has_work
CREATE INDEX ps_idx_catalog_offers_pending ON ps_catalog_offers (id)
    WHERE match_status = 'pending' AND withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (matched_title_id) WHERE matched_title_id IS NOT NULL;  -- serves: title events and orphan sweep
CREATE INDEX ps_idx_catalog_offers_unit ON ps_catalog_offers (matched_unit_id, source_id) WHERE matched_unit_id IS NOT NULL;  -- serves: offers per unit in comparison
CREATE INDEX ps_idx_catalog_offers_match_key ON ps_catalog_offers (match_key) WHERE withdrawn_generation IS NULL;  -- serves: rematch when a title gains a lookup key
CREATE INDEX ps_idx_catalog_offers_prune ON ps_catalog_offers (withdrawn_at, id) WHERE withdrawn_at IS NOT NULL;  -- serves: retention

CREATE TABLE ps_catalog_offer_variants (
    id TEXT PRIMARY KEY NOT NULL,
    offer_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    variant_key TEXT NOT NULL,
    valid_from_generation INTEGER NOT NULL CHECK (valid_from_generation >= 1),
    valid_to_generation INTEGER,
    closed_at TEXT,
    display_title TEXT NOT NULL,
    group_title TEXT,
    quality_tier TEXT,
    language_hints_json TEXT NOT NULL DEFAULT '[]',
    duration_seconds INTEGER CHECK (duration_seconds BETWEEN 1 AND 604800),
    host TEXT NOT NULL,
    url_shape TEXT NOT NULL,
    extension TEXT,
    transport TEXT NOT NULL,
    url_encrypted TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    FOREIGN KEY (offer_id, source_id) REFERENCES ps_catalog_offers (id, source_id) ON DELETE CASCADE,
    CHECK (valid_to_generation IS NULL OR valid_to_generation > valid_from_generation),
    CHECK ((valid_to_generation IS NULL) = (closed_at IS NULL)),
    UNIQUE (offer_id, variant_key, valid_from_generation)
);
-- at most one open row per variant; the unique key above also serves "variants of an offer"
CREATE UNIQUE INDEX ps_idx_catalog_offer_variants_live
    ON ps_catalog_offer_variants (offer_id, variant_key) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_variants_from ON ps_catalog_offer_variants (source_id, valid_from_generation, id);  -- serves: finalization and discard of opened variants
-- serve: finalization and discard of closed variants
CREATE INDEX ps_idx_catalog_offer_variants_to
    ON ps_catalog_offer_variants (source_id, valid_to_generation, id) WHERE valid_to_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offer_variants_prune ON ps_catalog_offer_variants (closed_at, id) WHERE closed_at IS NOT NULL;  -- serves: retention

CREATE TABLE ps_catalog_offer_candidates (
    offer_id TEXT NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    rank INTEGER NOT NULL CHECK (rank BETWEEN 1 AND 5),
    title_id TEXT NOT NULL,
    unit_id TEXT,
    unit_kind TEXT,
    score INTEGER NOT NULL CHECK (score BETWEEN 0 AND 100),
    band TEXT NOT NULL,
    components_json TEXT NOT NULL,
    conflicts_json TEXT NOT NULL DEFAULT '[]',
    matcher_version TEXT NOT NULL,
    match_revision INTEGER NOT NULL,
    evaluated_at TEXT NOT NULL,
    CHECK ((unit_id IS NULL) = (unit_kind IS NULL)),
    PRIMARY KEY (offer_id, rank)
);
CREATE INDEX ps_idx_catalog_offer_candidates_title ON ps_catalog_offer_candidates (title_id, offer_id);  -- serves: title events and orphan sweep

CREATE TABLE ps_catalog_comparisons (
    unit_id TEXT PRIMARY KEY NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    library_id TEXT,
    root_folder_id TEXT,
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
    matched_offer_count INTEGER NOT NULL CHECK (matched_offer_count >= 0),
    offers_capped INTEGER NOT NULL DEFAULT 0 CHECK (offers_capped IN (0, 1)),
    reasons_json TEXT NOT NULL DEFAULT '[]',
    input_fingerprint TEXT NOT NULL,
    evaluator_version TEXT NOT NULL,
    evaluated_at TEXT NOT NULL,
    recheck_at TEXT
);
CREATE INDEX ps_idx_catalog_comparisons_sort ON ps_catalog_comparisons (sort_key, unit_id);  -- serves: listing without filter
CREATE INDEX ps_idx_catalog_comparisons_outcome ON ps_catalog_comparisons (outcome, sort_key, unit_id);  -- serves: filter outcome; summary
CREATE INDEX ps_idx_catalog_comparisons_facet ON ps_catalog_comparisons (facet, outcome, sort_key, unit_id);  -- serves: filter facet + outcome; summary by facet
CREATE INDEX ps_idx_catalog_comparisons_library ON ps_catalog_comparisons (library_id, outcome, sort_key, unit_id);  -- serves: filter library + outcome; summary by library
CREATE INDEX ps_idx_catalog_comparisons_title ON ps_catalog_comparisons (title_id, unit_id);  -- serves: filter title; requeue by title
-- serve: requeue when a root changes state
CREATE INDEX ps_idx_catalog_comparisons_root ON ps_catalog_comparisons (root_folder_id, unit_id)
    WHERE root_folder_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_comparisons_recheck ON ps_catalog_comparisons (recheck_at, unit_id) WHERE recheck_at IS NOT NULL;  -- serves: time-driven requeue
CREATE INDEX ps_idx_catalog_comparisons_evaluated ON ps_catalog_comparisons (evaluated_at, unit_id);  -- serves: daily convergence sweep
CREATE INDEX ps_idx_catalog_comparisons_best_offer ON ps_catalog_comparisons (best_offer_id) WHERE best_offer_id IS NOT NULL;

CREATE TABLE ps_catalog_comparison_queue (
    unit_id TEXT PRIMARY KEY NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    dirty_revision INTEGER NOT NULL DEFAULT 1 CHECK (dirty_revision >= 1),
    enqueued_at TEXT NOT NULL
);
CREATE INDEX ps_idx_catalog_comparison_queue_order ON ps_catalog_comparison_queue (enqueued_at, unit_id);
CREATE INDEX ps_idx_catalog_comparison_queue_title ON ps_catalog_comparison_queue (title_id);

CREATE TABLE ps_catalog_review_items (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL,
    match_input_fingerprint TEXT NOT NULL,
    offer_id TEXT REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    reason TEXT NOT NULL,
    status TEXT NOT NULL,
    evidence_json TEXT NOT NULL CHECK (length(evidence_json) <= 8192),
    resolution TEXT,
    resolved_title_id TEXT,
    resolved_unit_id TEXT,
    resolved_unit_kind TEXT,
    resolved_by_user_id TEXT,
    resolved_at TEXT,
    closed_reason TEXT,
    closed_by_user_id TEXT,
    closed_at TEXT,
    reopened_from_id TEXT,
    revision INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK ((resolution IS NULL) = (resolved_at IS NULL)),
    CHECK ((resolved_unit_id IS NULL) = (resolved_unit_kind IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_open
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'open';
-- the one effective decision per logical offer
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_effective
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'resolved';
CREATE INDEX ps_idx_catalog_review_items_inbox ON ps_catalog_review_items (status, created_at, id);  -- serves: inbox by status
CREATE INDEX ps_idx_catalog_review_items_source ON ps_catalog_review_items (source_id, status, created_at, id);  -- serves: inbox by source
CREATE INDEX ps_idx_catalog_review_items_reason ON ps_catalog_review_items (reason, created_at, id) WHERE status = 'open';  -- serves: open inbox by reason
CREATE INDEX ps_idx_catalog_review_items_offer ON ps_catalog_review_items (offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_review_items_target ON ps_catalog_review_items (resolved_title_id) WHERE status = 'resolved';  -- serves: title events (decisions whose target disappeared)
CREATE INDEX ps_idx_catalog_review_items_prune ON ps_catalog_review_items (closed_at, id) WHERE status = 'superseded';  -- serves: retention of system-closed items

CREATE TABLE ps_catalog_acquisition_plans (
    id TEXT PRIMARY KEY NOT NULL,
    status TEXT NOT NULL,
    scope_json TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    item_count INTEGER NOT NULL CHECK (item_count BETWEEN 0 AND 2500),
    excluded_count INTEGER NOT NULL CHECK (excluded_count >= 0),
    estimated_bytes INTEGER,
    stale_reason TEXT,
    created_by_user_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX ps_idx_catalog_acquisition_plans_created ON ps_catalog_acquisition_plans (created_at, id);
CREATE INDEX ps_idx_catalog_acquisition_plans_status ON ps_catalog_acquisition_plans (status, created_at, id);
-- serve: expiry of draft and stale plans
CREATE INDEX ps_idx_catalog_acquisition_plans_expiry ON ps_catalog_acquisition_plans (expires_at, id)
    WHERE status IN ('draft', 'stale');
-- serve: retention of terminal plans
CREATE INDEX ps_idx_catalog_acquisition_plans_prune ON ps_catalog_acquisition_plans (updated_at, id)
    WHERE status IN ('expired', 'discarded');

CREATE TABLE ps_catalog_acquisition_plan_items (
    plan_id TEXT NOT NULL REFERENCES ps_catalog_acquisition_plans (id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 2500),
    unit_id TEXT NOT NULL,
    unit_kind TEXT NOT NULL,
    title_id TEXT NOT NULL,
    source_id TEXT,
    offer_id TEXT REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_variant_id TEXT REFERENCES ps_catalog_offer_variants (id) ON DELETE SET NULL,
    decision TEXT NOT NULL,
    exclusion_reason TEXT,
    comparison_fingerprint TEXT NOT NULL,
    evidence_json TEXT NOT NULL CHECK (length(evidence_json) <= 4096),
    PRIMARY KEY (plan_id, ordinal),
    UNIQUE (plan_id, unit_id)
);
CREATE INDEX ps_idx_catalog_acquisition_plan_items_unit ON ps_catalog_acquisition_plan_items (unit_id, plan_id);  -- serves: plans to mark stale when a unit is recomputed
-- serve: plans to mark stale when a source activates or is deleted
CREATE INDEX ps_idx_catalog_acquisition_plan_items_source
    ON ps_catalog_acquisition_plan_items (source_id, plan_id) WHERE source_id IS NOT NULL;
-- serve: prune guards and FK maintenance
CREATE INDEX ps_idx_catalog_acquisition_plan_items_offer
    ON ps_catalog_acquisition_plan_items (offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_acquisition_plan_items_variant
    ON ps_catalog_acquisition_plan_items (offer_variant_id) WHERE offer_variant_id IS NOT NULL;

CREATE TABLE ps_catalog_job_state (
    state_key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL CHECK (length(value_json) <= 4096),
    updated_at TEXT NOT NULL
);
```

## 6. DDL — PostgreSQL (`crates/scryer/src/db/primescryer/postgres/0001_catalog_sources.sql`)

Mesmas tabelas, colunas, `CHECK` e índices. Diferenças: `bigint`, `integer`, `boolean`, `timestamp with time zone` e `COLLATE "C"` nas colunas de texto ordenadas.

```sql
CREATE TABLE ps_catalog_sources (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    name text NOT NULL,
    adapter text NOT NULL,
    origin text NOT NULL,
    url_encrypted text,
    display_host text,
    url_revision bigint NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    settings_revision bigint NOT NULL DEFAULT 0 CHECK (settings_revision >= 0),
    requeued_settings_revision bigint NOT NULL DEFAULT 0,
    lifecycle_state text NOT NULL DEFAULT 'active',
    enabled boolean NOT NULL DEFAULT true,
    network_policy text NOT NULL DEFAULT 'public_only',
    acquisition_mode text NOT NULL DEFAULT 'disabled',
    sync_interval_seconds bigint NOT NULL DEFAULT 86400
        CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at timestamp with time zone,
    last_attempt_at timestamp with time zone,
    last_attempt_outcome text,
    last_attempt_reason text,
    http_etag text,
    http_last_modified text,
    validators_url_revision bigint,
    last_generation bigint NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    active_snapshot_id text COLLATE "C",
    active_generation bigint,
    created_by_user_id text,
    deletion_requested_at timestamp with time zone,
    deletion_requested_by_user_id text,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    CHECK ((active_snapshot_id IS NULL) = (active_generation IS NULL)),
    CHECK (active_generation IS NULL OR active_generation BETWEEN 1 AND last_generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled AND lifecycle_state = 'active' AND next_sync_at IS NOT NULL;
CREATE INDEX ps_idx_catalog_sources_deleting ON ps_catalog_sources (id) WHERE lifecycle_state = 'deleting';

CREATE TABLE ps_catalog_source_snapshots (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation >= 1),
    trigger_source text NOT NULL,
    status text NOT NULL,
    failure_reason text,
    owner_token text,
    lease_expires_at timestamp with time zone,
    base_generation bigint,
    config_revision bigint NOT NULL,
    entries_read bigint NOT NULL DEFAULT 0,
    entries_accepted bigint NOT NULL DEFAULT 0,
    entries_rejected bigint NOT NULL DEFAULT 0,
    rejections_json text NOT NULL DEFAULT '{}',
    offers_new bigint NOT NULL DEFAULT 0,
    offers_returned bigint NOT NULL DEFAULT 0,
    offers_reidentified bigint NOT NULL DEFAULT 0,
    offers_withdrawn bigint NOT NULL DEFAULT 0,
    variants_opened bigint NOT NULL DEFAULT 0,
    variants_closed bigint NOT NULL DEFAULT 0,
    bytes_read bigint NOT NULL DEFAULT 0,
    content_fingerprint text,
    job_run_id text,
    started_at timestamp with time zone NOT NULL,
    completed_at timestamp with time zone,
    activated_at timestamp with time zone,
    superseded_at timestamp with time zone,
    finalize_phase text,
    finalize_cursor text,
    finalized_at timestamp with time zone,
    CHECK (entries_read = entries_accepted + entries_rejected),
    CHECK ((owner_token IS NULL) = (lease_expires_at IS NULL)),
    UNIQUE (source_id, generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_open
    ON ps_catalog_source_snapshots (source_id) WHERE status IN ('pending', 'discarding');
CREATE UNIQUE INDEX ps_idx_catalog_source_snapshots_one_active
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'active';
CREATE INDEX ps_idx_catalog_source_snapshots_lease
    ON ps_catalog_source_snapshots (lease_expires_at, id) WHERE status IN ('pending', 'discarding');
CREATE INDEX ps_idx_catalog_source_snapshots_unfinalized
    ON ps_catalog_source_snapshots (activated_at, id)
    WHERE activated_at IS NOT NULL AND finalized_at IS NULL;

CREATE TABLE ps_catalog_offers (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text COLLATE "C" NOT NULL,
    key_scheme text NOT NULL,
    key_version integer NOT NULL CHECK (key_version >= 1),
    kind text NOT NULL,
    provider_public_id text,
    display_title text NOT NULL,
    match_key text COLLATE "C" NOT NULL,
    year integer CHECK (year BETWEEN 1870 AND 2200),
    season_number integer CHECK (season_number BETWEEN 0 AND 10000),
    episode_number integer CHECK (episode_number BETWEEN 0 AND 100000),
    episode_end integer CHECK (episode_end BETWEEN 0 AND 100000),
    absolute_number integer CHECK (absolute_number BETWEEN 0 AND 100000),
    match_input_fingerprint text NOT NULL,
    first_seen_generation bigint NOT NULL CHECK (first_seen_generation >= 1),
    withdrawn_generation bigint,
    withdrawn_at timestamp with time zone,
    identity_conflict boolean NOT NULL DEFAULT false,
    match_status text NOT NULL DEFAULT 'pending',
    match_revision bigint NOT NULL DEFAULT 0,
    match_origin text,
    matched_title_id text COLLATE "C",
    matched_unit_id text COLLATE "C",
    matched_unit_kind text,
    match_score integer CHECK (match_score BETWEEN 0 AND 100),
    matcher_version text,
    matched_at timestamp with time zone,
    CHECK (withdrawn_generation IS NULL OR withdrawn_generation > first_seen_generation),
    CHECK ((withdrawn_generation IS NULL) = (withdrawn_at IS NULL)),
    CHECK (episode_end IS NULL OR (episode_number IS NOT NULL AND episode_end > episode_number)),
    CHECK ((matched_unit_id IS NULL) = (matched_unit_kind IS NULL)),
    CHECK (matched_unit_id IS NULL OR matched_title_id IS NOT NULL),
    UNIQUE (id, source_id),
    UNIQUE (source_id, offer_key, first_seen_generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_offers_live
    ON ps_catalog_offers (source_id, offer_key) WHERE withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_by_title ON ps_catalog_offers
    (source_id, match_key, id, first_seen_generation, withdrawn_generation);
CREATE INDEX ps_idx_catalog_offers_by_status ON ps_catalog_offers
    (source_id, match_status, match_key, id, first_seen_generation, withdrawn_generation);
CREATE INDEX ps_idx_catalog_offers_by_kind ON ps_catalog_offers
    (source_id, kind, match_key, id, first_seen_generation, withdrawn_generation);
CREATE INDEX ps_idx_catalog_offers_withdrawn ON ps_catalog_offers
    (source_id, withdrawn_generation, id) WHERE withdrawn_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_first_seen ON ps_catalog_offers (source_id, first_seen_generation, id);
CREATE INDEX ps_idx_catalog_offers_pending ON ps_catalog_offers (id)
    WHERE match_status = 'pending' AND withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (matched_title_id) WHERE matched_title_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_unit ON ps_catalog_offers (matched_unit_id, source_id) WHERE matched_unit_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_offers_match_key ON ps_catalog_offers (match_key) WHERE withdrawn_generation IS NULL;
CREATE INDEX ps_idx_catalog_offers_prune ON ps_catalog_offers (withdrawn_at, id) WHERE withdrawn_at IS NOT NULL;

CREATE TABLE ps_catalog_offer_variants (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    offer_id text COLLATE "C" NOT NULL,
    source_id text COLLATE "C" NOT NULL,
    variant_key text COLLATE "C" NOT NULL,
    valid_from_generation bigint NOT NULL CHECK (valid_from_generation >= 1),
    valid_to_generation bigint,
    closed_at timestamp with time zone,
    display_title text NOT NULL,
    group_title text,
    quality_tier text,
    language_hints_json text NOT NULL DEFAULT '[]',
    duration_seconds integer CHECK (duration_seconds BETWEEN 1 AND 604800),
    host text NOT NULL,
    url_shape text NOT NULL,
    extension text,
    transport text NOT NULL,
    url_encrypted text NOT NULL,
    observed_at timestamp with time zone NOT NULL,
    FOREIGN KEY (offer_id, source_id) REFERENCES ps_catalog_offers (id, source_id) ON DELETE CASCADE,
    CHECK (valid_to_generation IS NULL OR valid_to_generation > valid_from_generation),
    CHECK ((valid_to_generation IS NULL) = (closed_at IS NULL)),
    UNIQUE (offer_id, variant_key, valid_from_generation)
);
CREATE UNIQUE INDEX ps_idx_catalog_offer_variants_live
    ON ps_catalog_offer_variants (offer_id, variant_key) WHERE valid_to_generation IS NULL;
CREATE INDEX ps_idx_catalog_offer_variants_from ON ps_catalog_offer_variants (source_id, valid_from_generation, id);
CREATE INDEX ps_idx_catalog_offer_variants_to
    ON ps_catalog_offer_variants (source_id, valid_to_generation, id) WHERE valid_to_generation IS NOT NULL;
CREATE INDEX ps_idx_catalog_offer_variants_prune ON ps_catalog_offer_variants (closed_at, id) WHERE closed_at IS NOT NULL;

CREATE TABLE ps_catalog_offer_candidates (
    offer_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_offers (id) ON DELETE CASCADE,
    rank integer NOT NULL CHECK (rank BETWEEN 1 AND 5),
    title_id text COLLATE "C" NOT NULL,
    unit_id text COLLATE "C",
    unit_kind text,
    score integer NOT NULL CHECK (score BETWEEN 0 AND 100),
    band text NOT NULL,
    components_json text NOT NULL,
    conflicts_json text NOT NULL DEFAULT '[]',
    matcher_version text NOT NULL,
    match_revision bigint NOT NULL,
    evaluated_at timestamp with time zone NOT NULL,
    CHECK ((unit_id IS NULL) = (unit_kind IS NULL)),
    PRIMARY KEY (offer_id, rank)
);
CREATE INDEX ps_idx_catalog_offer_candidates_title ON ps_catalog_offer_candidates (title_id, offer_id);

CREATE TABLE ps_catalog_comparisons (
    unit_id text COLLATE "C" PRIMARY KEY NOT NULL,
    unit_kind text NOT NULL,
    title_id text COLLATE "C" NOT NULL,
    library_id text COLLATE "C",
    root_folder_id text COLLATE "C",
    facet text NOT NULL,
    sort_key text COLLATE "C" NOT NULL,
    expectation text NOT NULL,
    possession text NOT NULL,
    quality text NOT NULL,
    offer_state text NOT NULL,
    eligibility text NOT NULL,
    workflow text NOT NULL,
    outcome text NOT NULL,
    best_offer_id text COLLATE "C" REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    matched_offer_count integer NOT NULL CHECK (matched_offer_count >= 0),
    offers_capped boolean NOT NULL DEFAULT false,
    reasons_json text NOT NULL DEFAULT '[]',
    input_fingerprint text NOT NULL,
    evaluator_version text NOT NULL,
    evaluated_at timestamp with time zone NOT NULL,
    recheck_at timestamp with time zone
);
CREATE INDEX ps_idx_catalog_comparisons_sort ON ps_catalog_comparisons (sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_outcome ON ps_catalog_comparisons (outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_facet ON ps_catalog_comparisons (facet, outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_library ON ps_catalog_comparisons (library_id, outcome, sort_key, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_title ON ps_catalog_comparisons (title_id, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_root ON ps_catalog_comparisons (root_folder_id, unit_id)
    WHERE root_folder_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_comparisons_recheck ON ps_catalog_comparisons (recheck_at, unit_id) WHERE recheck_at IS NOT NULL;
CREATE INDEX ps_idx_catalog_comparisons_evaluated ON ps_catalog_comparisons (evaluated_at, unit_id);
CREATE INDEX ps_idx_catalog_comparisons_best_offer ON ps_catalog_comparisons (best_offer_id) WHERE best_offer_id IS NOT NULL;

CREATE TABLE ps_catalog_comparison_queue (
    unit_id text COLLATE "C" PRIMARY KEY NOT NULL,
    unit_kind text NOT NULL,
    title_id text COLLATE "C" NOT NULL,
    dirty_revision bigint NOT NULL DEFAULT 1 CHECK (dirty_revision >= 1),
    enqueued_at timestamp with time zone NOT NULL
);
CREATE INDEX ps_idx_catalog_comparison_queue_order ON ps_catalog_comparison_queue (enqueued_at, unit_id);
CREATE INDEX ps_idx_catalog_comparison_queue_title ON ps_catalog_comparison_queue (title_id);

CREATE TABLE ps_catalog_review_items (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text COLLATE "C" NOT NULL,
    match_input_fingerprint text NOT NULL,
    offer_id text COLLATE "C" REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    status text NOT NULL,
    evidence_json text NOT NULL CHECK (length(evidence_json) <= 8192),
    resolution text,
    resolved_title_id text COLLATE "C",
    resolved_unit_id text COLLATE "C",
    resolved_unit_kind text,
    resolved_by_user_id text,
    resolved_at timestamp with time zone,
    closed_reason text,
    closed_by_user_id text,
    closed_at timestamp with time zone,
    reopened_from_id text,
    revision bigint NOT NULL DEFAULT 0,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    CHECK ((resolution IS NULL) = (resolved_at IS NULL)),
    CHECK ((resolved_unit_id IS NULL) = (resolved_unit_kind IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_open
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'open';
CREATE UNIQUE INDEX ps_idx_catalog_review_items_one_effective
    ON ps_catalog_review_items (source_id, offer_key) WHERE status = 'resolved';
CREATE INDEX ps_idx_catalog_review_items_inbox ON ps_catalog_review_items (status, created_at, id);
CREATE INDEX ps_idx_catalog_review_items_source ON ps_catalog_review_items (source_id, status, created_at, id);
CREATE INDEX ps_idx_catalog_review_items_reason ON ps_catalog_review_items (reason, created_at, id) WHERE status = 'open';
CREATE INDEX ps_idx_catalog_review_items_offer ON ps_catalog_review_items (offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_review_items_target ON ps_catalog_review_items (resolved_title_id) WHERE status = 'resolved';
CREATE INDEX ps_idx_catalog_review_items_prune ON ps_catalog_review_items (closed_at, id) WHERE status = 'superseded';

CREATE TABLE ps_catalog_acquisition_plans (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    status text NOT NULL,
    scope_json text NOT NULL,
    fingerprint text NOT NULL,
    item_count integer NOT NULL CHECK (item_count BETWEEN 0 AND 2500),
    excluded_count integer NOT NULL CHECK (excluded_count >= 0),
    estimated_bytes bigint,
    stale_reason text,
    created_by_user_id text NOT NULL,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL,
    expires_at timestamp with time zone NOT NULL
);
CREATE INDEX ps_idx_catalog_acquisition_plans_created ON ps_catalog_acquisition_plans (created_at, id);
CREATE INDEX ps_idx_catalog_acquisition_plans_status ON ps_catalog_acquisition_plans (status, created_at, id);
CREATE INDEX ps_idx_catalog_acquisition_plans_expiry ON ps_catalog_acquisition_plans (expires_at, id)
    WHERE status IN ('draft', 'stale');
CREATE INDEX ps_idx_catalog_acquisition_plans_prune ON ps_catalog_acquisition_plans (updated_at, id)
    WHERE status IN ('expired', 'discarded');

CREATE TABLE ps_catalog_acquisition_plan_items (
    plan_id text COLLATE "C" NOT NULL
        REFERENCES ps_catalog_acquisition_plans (id) ON DELETE CASCADE,
    ordinal integer NOT NULL CHECK (ordinal BETWEEN 1 AND 2500),
    unit_id text COLLATE "C" NOT NULL,
    unit_kind text NOT NULL,
    title_id text COLLATE "C" NOT NULL,
    source_id text COLLATE "C",
    offer_id text COLLATE "C" REFERENCES ps_catalog_offers (id) ON DELETE SET NULL,
    offer_variant_id text COLLATE "C" REFERENCES ps_catalog_offer_variants (id) ON DELETE SET NULL,
    decision text NOT NULL,
    exclusion_reason text,
    comparison_fingerprint text NOT NULL,
    evidence_json text NOT NULL CHECK (length(evidence_json) <= 4096),
    PRIMARY KEY (plan_id, ordinal),
    UNIQUE (plan_id, unit_id)
);
CREATE INDEX ps_idx_catalog_acquisition_plan_items_unit ON ps_catalog_acquisition_plan_items (unit_id, plan_id);
CREATE INDEX ps_idx_catalog_acquisition_plan_items_source
    ON ps_catalog_acquisition_plan_items (source_id, plan_id) WHERE source_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_acquisition_plan_items_offer
    ON ps_catalog_acquisition_plan_items (offer_id) WHERE offer_id IS NOT NULL;
CREATE INDEX ps_idx_catalog_acquisition_plan_items_variant
    ON ps_catalog_acquisition_plan_items (offer_variant_id) WHERE offer_variant_id IS NOT NULL;

CREATE TABLE ps_catalog_job_state (
    state_key text COLLATE "C" PRIMARY KEY NOT NULL,
    value_json text NOT NULL CHECK (length(value_json) <= 4096),
    updated_at timestamp with time zone NOT NULL
);
```

## 7. Regras de consulta

1. **Ponteiro e linhas na mesma instrução.** Toda leitura de oferta ou variante junta `ps_catalog_sources` e lê `active_generation` na mesma instrução SQL. Nenhuma leitura guarda a geração numa instrução e usa em outra. Assim o PostgreSQL em READ COMMITTED e o SQLite veem o mesmo estado.
2. **Vigência semiaberta.** Uma linha com `[de, até)` é visível na geração `G` quando `de <= G AND (até IS NULL OR G < até)`. Vale para ofertas (`first_seen_generation`, `withdrawn_generation`) e variantes (`valid_from_generation`, `valid_to_generation`).
3. **Fonte em exclusão não tem nada visível:** a consulta exige `lifecycle_state = 'active'`, e a exclusão anula o ponteiro.
4. **Cursor leva a geração.** O cursor opaco de ofertas carrega `(active_generation, match_key, id)`. Se a geração ativa mudou, a consulta recusa com `CATALOG_SOURCE_PAGE_CURSOR_STALE` e o cliente recomeça.
5. **Histórico é de metadados e presença.** A presença numa geração passada `H` se lê com a mesma regra 2, enquanto as linhas fechadas estiverem dentro da retenção. Snapshots guardam só contagens.
6. **Comparação é projeção.** Cada linha traz `evaluated_at`. A API expõe `pendingRecalculation` (há linha na fila) e, no snapshot, `finalizing` (ativado e ainda não finalizado).

**Ofertas presentes, por título** (índice `ps_idx_catalog_offers_by_title`):

```sql
SELECT o.id, o.display_title, o.kind, o.year, o.season_number, o.episode_number,
       o.match_status, o.matched_title_id, s.active_generation
FROM ps_catalog_sources AS s
JOIN ps_catalog_offers AS o ON o.source_id = s.id
WHERE s.id = :source_id AND s.lifecycle_state = 'active'
  AND o.first_seen_generation <= s.active_generation
  AND (o.withdrawn_generation IS NULL OR s.active_generation < o.withdrawn_generation)
  AND (o.match_key, o.id) > (:after_key, :after_id)
ORDER BY o.match_key, o.id
LIMIT :page_size;
```

Página vazia: uma leitura da fonte decide entre fim da lista e cursor obsoleto.

**Variantes visíveis de uma oferta** (chave única `(offer_id, variant_key, valid_from_generation)`):

```sql
SELECT v.variant_key, v.display_title, v.quality_tier, v.transport, v.host, v.extension
FROM ps_catalog_offers AS o
JOIN ps_catalog_sources AS s ON s.id = o.source_id
JOIN ps_catalog_offer_variants AS v ON v.offer_id = o.id
WHERE o.id = :offer_id AND s.lifecycle_state = 'active'
  AND v.valid_from_generation <= s.active_generation
  AND (v.valid_to_generation IS NULL OR s.active_generation < v.valid_to_generation)
ORDER BY v.variant_key
LIMIT 64;
```

**Ofertas casadas por unidade, no comparador** (índice `ps_idx_catalog_offers_unit`; até 20 por unidade):

```sql
SELECT unit_id, offer_id, source_id, present, acquisition_mode, last_attempt_outcome, active_snapshot_id
FROM (
  SELECT o.matched_unit_id AS unit_id, o.id AS offer_id, o.source_id,
         CASE WHEN o.withdrawn_generation IS NULL OR s.active_generation < o.withdrawn_generation
              THEN 1 ELSE 0 END AS present,
         s.acquisition_mode, s.last_attempt_outcome, s.active_snapshot_id,
         ROW_NUMBER() OVER (PARTITION BY o.matched_unit_id
                            ORDER BY CASE WHEN o.withdrawn_generation IS NULL THEN 0 ELSE 1 END,
                                     o.match_score DESC, o.id) AS rn
  FROM ps_catalog_offers AS o
  JOIN ps_catalog_sources AS s ON s.id = o.source_id
  WHERE o.matched_unit_id IN (:unit_ids) AND o.match_status = 'matched'
    AND s.lifecycle_state = 'active'
    AND o.first_seen_generation <= s.active_generation
) AS ranked
WHERE rn <= 21;
```

A 21ª linha só indica que há mais de 20 (`offers_capped = 1`). A contagem exata usa `COUNT` com o mesmo predicado, só quando a API pede.

**Decisões efetivas em lote:** `WHERE status = 'resolved' AND (source_id, offer_key) IN (…)`, servida por `ps_idx_catalog_review_items_one_effective`.

## 8. Protocolo de sincronização

**Ponto de entrada único.** `CatalogSourceSyncService::run(source_id, trigger, input)` atende o job, o disparo manual e o upload. Ele toma um lock em memória por fonte (`try_lock`; ocupado → `CATALOG_SOURCE_SYNC_IN_PROGRESS`). O lock evita trabalho duplicado no processo. A posse durável é o lease no banco, que protege contra reinício e contra escritor atrasado.

1. **Pré-condições.** Fonte com `lifecycle_state = 'active'` (senão `CATALOG_SOURCE_DELETING`), habilitada (senão `CATALOG_SOURCE_DISABLED`), origem compatível com o gatilho (senão `CATALOG_SOURCE_ORIGIN_MISMATCH`). Se houver snapshot `pending` ou `discarding` da fonte: com lease vencido, o serviço o descarta primeiro; com lease válido, recusa `CATALOG_SOURCE_SYNC_IN_PROGRESS`.
2. **Leitura.** URL: GET com `If-None-Match`/`If-Modified-Since` só se `validators_url_revision = url_revision`. Resposta 304: grava `last_attempt_* = not_modified` e `next_sync_at` numa única atualização da fonte. Fim.
3. **Diff em streaming, só leitura.** Lotes de 2 000 entradas. Para cada lote, uma leitura das linhas vivas pelas chaves (`ps_idx_catalog_offers_live`) e das variantes vivas dessas ofertas. Enquanto nada difere, nada é escrito.
4. **Reivindicação (claim)** na primeira diferença, inclusive uma retirada descoberta no passo 6, numa transação:
   ```sql
   UPDATE ps_catalog_sources SET last_generation = last_generation + 1, updated_at = :now
   WHERE id = :id AND lifecycle_state = 'active' AND url_revision = :config_revision
     AND COALESCE(active_generation, 0) = :base_generation;
   -- exactly 1 row, then:
   INSERT INTO ps_catalog_source_snapshots (id, source_id, generation, status, owner_token,
     lease_expires_at, base_generation, config_revision, trigger_source, started_at)
   VALUES (:sid, :id, (SELECT last_generation FROM ps_catalog_sources WHERE id = :id),
           'pending', :token, :now_plus_120s, :base_generation, :config_revision, :trigger, :now);
   ```
   Zero linhas no `UPDATE` → `CATALOG_SOURCE_SYNC_SUPERSEDED`. Violação de `one_open` → `CATALOG_SOURCE_SYNC_IN_PROGRESS`, classificada pelo tipo de violação de unicidade do `sqlx`, nunca pelo texto. O token é um UUID aleatório. A geração fica gravada antes da primeira escrita de linha.
5. **Escrita em estágio.** Cada lote é uma transação que começa renovando o lease com verificação de posse:
   ```sql
   UPDATE ps_catalog_source_snapshots SET lease_expires_at = :now_plus_120s
   WHERE id = :sid AND owner_token = :token AND status = 'pending';
   ```
   Zero linhas → aborta com `CATALOG_SOURCE_SYNC_LEASE_LOST`. Depois, com a geração pendente `g`:
   - oferta lógica nova ou de volta → nova linha em `ps_catalog_offers` com `first_seen_generation = g`;
   - entrada de casamento mudou (só no esquema `provider`) → `withdrawn_generation = g` na linha viva e nova linha com `first_seen_generation = g`, contada em `offers_reidentified`;
   - variante nova → linha com `valid_from_generation = g`; variante que sumiu de oferta presente → `valid_to_generation = g` e `closed_at`.
   Pela regra semiaberta, tudo isso fica invisível enquanto o ativo for menor que `g`. O lease é renovado ao menos a cada 30 s, mesmo em lote sem diferença.
6. **Fim da leitura.** Completude: `CATALOG_SOURCE_TRUNCATED` (EOF dentro de uma entrada, ou bytes diferentes do `Content-Length`) e limites. Passagem de retiradas: as ofertas vivas da fonte são lidas em ordem de chave, em páginas de 10 000; as não vistas recebem `withdrawn_generation = g` e suas variantes vivas `valid_to_generation = g`. Guardas: nenhuma entrada aceita → `CATALOG_SOURCE_EMPTY`; retirada de mais de 50% das ofertas vivas sem `allowMassWithdrawal` → `CATALOG_SOURCE_MASS_WITHDRAWAL`. Se nunca houve claim, a tentativa grava só `last_attempt_* = unchanged`, os validadores HTTP e `next_sync_at`: nenhuma linha de snapshot, nenhum evento.
7. **Publicação.** Uma transação curta, de tamanho fixo:
   - verifica posse (`owner_token`, `status = 'pending'`), fonte ativa, `url_revision = config_revision` e `COALESCE(active_generation, 0) = base_generation`; falha → `CATALOG_SOURCE_SYNC_SUPERSEDED` e descarte;
   - marca o ativo anterior `superseded` **antes** de marcar o novo `active` (o índice `one_active` é verificado por instrução);
   - grava no novo `status = 'active'`, `owner_token = NULL`, `lease_expires_at = NULL`, contagens e `activated_at`;
   - move `active_snapshot_id` e `active_generation`; grava `last_attempt_* = activated`, validadores e `next_sync_at`;
   - marca `stale` os planos `draft` com itens da fonte (`ps_idx_catalog_acquisition_plan_items_source`);
   - grava `CatalogSourceSnapshotActivated` com `append_domain_event_tx` (`crates/scryer-infrastructure-workflow/src/workflow/stores/core.rs:111`).
8. **Finalização** (fase do job, lotes de 5 000, cursor em `finalize_phase`/`finalize_cursor`): enfileira as unidades casadas de ofertas retiradas em `g` e de ofertas com variantes abertas ou fechadas em `g`, e marca `finalized_at`. Ofertas novas já nascem `pending` e seguem para o casamento.

**Descarte e recuperação.** O escritor que falha, ou a recuperação que encontra lease vencido, toma posse com:
```sql
UPDATE ps_catalog_source_snapshots SET status = 'discarding', owner_token = :new_token,
       lease_expires_at = :now_plus_120s
WHERE id = :sid AND status IN ('pending', 'discarding')
  AND (owner_token = :my_token OR lease_expires_at < :now);
```
Depois, em lotes de 5 000 linhas, cada um com renovação de posse: (1) apaga variantes com `valid_from_generation = g`; (2) reabre variantes com `valid_to_generation = g`; (3) apaga ofertas com `first_seen_generation = g`; (4) reabre ofertas com `withdrawn_generation = g`. A ordem respeita os índices únicos parciais. Cada passo seleciona por `(source_id, geração, id)` com `ORDER BY id LIMIT 5000`. Ao fim: `status = 'failed'`, `failure_reason` (o código original, ou `CATALOG_SOURCE_SYNC_INTERRUPTED`) e token nulo. A recuperação só toca snapshot com lease vencido. Um escritor atrasado falha na próxima renovação e para. Como `discarding` também ocupa `one_open`, nenhum claim novo começa antes de o descarte terminar.

**Hipótese de operação.** Uma instância do Scryer por banco. O lease usa o relógio da aplicação; 120 s com renovação a cada 30 s toleram pausas longas de I/O.

**Volume** (500 mil ofertas por snapshot, 50 mil títulos, teto de 1 milhão de entradas):
- corpo lido em pedaços (`response.chunk()`), com limite de bytes contado na leitura; `read_body_bounded` (`crates/scryer-outbound-http/src/lib.rs:1200`) não serve, porque junta o corpo inteiro;
- conjuntos de chaves vistas em memória: 16 bytes por oferta e por variante, cerca de 64 MB no teto contando o overhead **[I]**;
- conflitos de identidade em memória até 10 000 (`CATALOG_SOURCE_IDENTITY_CONFLICTS_EXCEEDED` acima);
- listas de IDs fatiadas abaixo de 32 766 binds (SQLite) e 65 535 (PostgreSQL);
- escrita proporcional à diferença; publicação de custo fixo; finalização e descarte em lotes limitados e retomáveis.

**Limitação residual.** O formato M3U não tem contagem nem checksum. Uma lista cortada com EOF limpo e menos de 50% de perda passa. Retirar não apaga título nem arquivo, e a volta da oferta restaura a presença.

## 9. Máquinas de estado

**Fonte.** `active` com `enabled` ligado ou desligado; `active → deleting` é irreversível ([seção 15](#15-exclusão-de-fonte)).

**Snapshot.**

```mermaid
stateDiagram-v2
  [*] --> pending: claim (primeira diferença)
  pending --> active: publicação (posse e base conferidas)
  pending --> discarding: falha, recusa, lease vencido, base mudou
  discarding --> discarding: lote de descarte (posse renovada)
  discarding --> failed: geração desfeita
  active --> superseded: outro snapshot publicado
```

`pending` nunca é promovido depois de perder a posse. Tentativa sem diferença não cria snapshot; o resultado fica em `last_attempt_*` da fonte.

**Casamento da oferta.** `pending → matched | review | unmatched` pelo job, publicado só se `match_revision` não mudou. `review → matched | unmatched` pela decisão do operador. Qualquer estado → `pending`, com `match_revision + 1`, quando o título casado some ou muda, ou quando um título ganha a `match_key` da oferta. A entrada de casamento da linha é imutável; mudança do provedor cria outra linha ([seção 10](#10-chave-de-oferta-e-variantes)).

**Item de revisão.**

```mermaid
stateDiagram-v2
  [*] --> open: revisão, conflito, entrada mudou, alvo removido
  open --> resolved: operador decide (revision confere)
  open --> superseded: sistema fecha (oferta retirada, casamento automático válido)
  resolved --> revoked: operador reabre (cria novo open)
  resolved --> replaced: nova decisão para a mesma oferta lógica
```

A decisão gravada em `resolved` nunca muda. Reabrir cria um item `open` novo com `reopened_from_id`.

**Plano.** `draft → stale` (snapshot da fonte publicado, unidade recalculada, revalidação com fingerprint diferente); `draft|stale → expired` (24 h); `draft|stale → discarded` (operador). Execução não existe no P0 (`CATALOG_SOURCE_PLAN_EXECUTION_UNAVAILABLE`).

## 10. Chave de oferta e variantes

**Requisito.** A chave sai de uma entrada sozinha, sem olhar as outras e sem exigir unicidade no snapshot. Entradas com a mesma chave no mesmo snapshot são **variantes da mesma oferta lógica**.

**Cálculo** **[decisão do dono D4]**: `offer_key = blake3_identity_hex(HashDomain::CatalogSourceOfferKey, tupla)` (`crates/scryer-application/src/helpers.rs:471`), 64 caracteres hex. A tupla é texto com codificação inequívoca: cada campo vira `<bytes em decimal>:<valor>`, campo ausente vira `~`, e os campos são concatenados na ordem fixa. `key_version = 1` entra na tupla e na coluna.

| Esquema | Quando | Tupla (ordem) |
| --- | --- | --- |
| `provider` | O caminho da URL tem a forma `/{movie\|series}/{u}/{p}/{id}.{ext}`, com `id` de 1 a 12 dígitos e tipo coerente | `provider`, versão, tipo, host canônico, id sem zeros à esquerda |
| `normalized` | Demais casos | `normalized`, versão, tipo, `match_key`, ano, temporada, episódio, fim do intervalo, número absoluto, `tvg-id` canônico |

- **Host canônico:** minúsculo, IDN em punycode, porta só se não for a padrão. O host é o namespace do provedor: dois servidores com o mesmo id não colidem. Trocar de host troca a identidade, e a guarda de retirada em massa avisa.
- **`tvg-id` canônico:** aparado, minúsculo, até 128 caracteres de `[a-z0-9._-]`; fora disso, ausente.
- **`match_key`:** `scryer_domain::title_spelling::title_lookup_form` (`crates/scryer-domain/src/title_spelling.rs:380`) do título limpo.
- **Tipo:** `movie` ou `episode`, pela forma da URL ou pela temporada e episódio lidos do título. Sem tipo → entrada rejeitada (`CATALOG_SOURCE_ENTRY_KIND_UNKNOWN`).
- **Nada da tupla vem de pedaço opaco da URL.** Usuário, senha, query e demais segmentos nunca entram.

**Entrada de casamento.** É `(match_key, ano, temporada, episódio, fim, absoluto)`, com fingerprint `HashDomain::CatalogSourceMatchInput`. No esquema `normalized`, ela já está na chave. No esquema `provider`, se a mesma chave aparece com outra entrada de casamento:
- entre snapshots: a linha viva é retirada em `g` e nasce outra (reidentificação); a decisão humana antiga não se aplica sozinha;
- no mesmo snapshot: a oferta é gravada com a menor entrada em ordem binária, `identity_conflict = 1` e `match_status = 'review'` (`CATALOG_SOURCE_REVIEW_IDENTITY_CONFLICT`). O resultado não depende da ordem das linhas.

**Título exibido da oferta:** o menor, em ordem binária, entre os títulos limpos vistos na geração em que a linha nasce. O dono da geração pendente pode reescrevê-lo enquanto a linha estiver em estágio.

**Variante.** `variant_key = blake3_identity_hex(HashDomain::CatalogSourceOfferVariant, tupla)`, com a mesma codificação, sobre campos permitidos: host canônico, forma da URL, id público, extensão, transporte, qualidade, idiomas ordenados, duração, título exibido e grupo saneados. Variantes iguais em todos esses campos são a mesma variante: a repetição conta `CATALOG_SOURCE_ENTRY_DUPLICATE`, e fica a URL da primeira (efeito só cosmético no P0, que não usa a URL). Mais de 64 variantes numa oferta recusa o snapshot (`CATALOG_SOURCE_TOO_MANY_VARIANTS`).

**Fingerprints.** O de variante é a própria `variant_key`. O do snapshot (`HashDomain::CatalogSourceSnapshotContent`) é calculado sobre os pares `(offer_key, variant_key)` aceitos em ordem binária, a partir do conjunto em memória no fim da leitura. Nenhum inclui URL nem pedaço dela. Consequência: um token girado dentro da URL não gera variante nova. O P0 nunca usa a URL de oferta; o executor do P1 relê a fonte antes de agir.

**Variantes `HashDomain` novas:** `CatalogSourceOfferKey`, `CatalogSourceOfferVariant`, `CatalogSourceSnapshotContent`, `CatalogSourceMatchInput`, `CatalogSourceComparisonInput`, `CatalogSourcePlan`, `CatalogSourceDeletionPreview`.

**Casos de aceite da chave** (`PSC-24`, `PSC-25`): permutar as linhas não muda chaves, variantes nem fingerprint; inserir ou remover uma variante não muda a chave das outras; retirada e volta mantêm a chave e criam nova linha de presença; o provedor retitular um id `provider` reidentifica e abre revisão; dois hosts com o mesmo id geram duas ofertas; a mesma senha sintética em todas as URLs não aparece em nenhuma chave nem fingerprint.

## 11. Casamento e score

**Ordem de evidência.**
1. **Decisão efetiva** (`status = 'resolved'`) para `(source_id, offer_key)`, aplicada só se `match_input_fingerprint` for igual e o alvo existir. Entrada diferente → revisão `CATALOG_SOURCE_REVIEW_INPUT_CHANGED`, com a decisão antiga como sugestão. Alvo removido → revisão `CATALOG_SOURCE_REVIEW_TARGET_REMOVED`.
2. **ID externo** explícito da entrada, buscado em `title_external_ids` pela porta em lote `find_titles_by_external_ids_batch` (`crates/scryer-application/src/ports.rs:2730`).
3. **Forma de busca** em `title_search_terms`.

Não há faixa de grafia relaxada no P0. `relaxed.rs` compara um par (`crates/scryer-application/src/library/title_matching/relaxed.rs:739`) e não tem recuperação limitada; fica para depois.

**Leitores estreitos.** A `PSC-26` cria no store `ps` um leitor que devolve pares `(chave, title_id)` direto do índice, até 6 títulos por chave (K + 1). Uma chave com 6 títulos vira ambiguidade (`CATALOG_SOURCE_REVIEW_TOO_MANY_CANDIDATES`), nunca corte silencioso. O leitor não usa `find_titles_by_lookup_key_shapes_batch` do store de títulos, que agrupa o resultado varrendo todos os títulos para cada conjunto de chaves (`crates/scryer-infrastructure-library/src/media/titles/store.rs:2383-2413`). Episódios vêm de uma leitura por tuplas `(title_id, temporada, episódio)`.

**Pesos.** Os de filme são os do score do legado (`PSC-15`, seção 2.2). Em episódio, 5 pontos saem do ano e vão para o episódio, porque o ano raramente vem na lista.

| Componente | Filme | Episódio | Nota |
| --- | --- | --- | --- |
| Identidade | 45 | 35 | ID externo igual: 1,00; forma de busca igual: 0,90 |
| Ano | 15 | 5 | igual: 1,00; ±1: 0,67; ausente: sem evidência |
| Duração | 25 | 10 | desvio ≤ 15%: 1,00; cai linear até 0 em 50%; ausente de um lado: sem evidência |
| Idioma | 5 | 5 | dica igual ao idioma original: 1,00; dicas presentes e diferentes: 0; sem dica: sem evidência |
| Coerência | 10 | 10 | tipo compatível com a faceta: 1,00 (incompatível é conflito duro) |
| Episódio | — | 35 | temporada e episódio existem: 1,00; só número absoluto, em anime: 0,80 |

**Aritmética.** Pontos em centésimos inteiros (0,90 × 45 = 4 050). Com `P` = soma dos pontos e `W` = soma dos pesos com evidência, ambos em centésimos: `score = floor((200 × P + W) / (2 × W))`, que é arredondamento meio para cima feito só com inteiros. Filme sem ano tem teto 94.

**Exemplos de fronteira (filme).**
- ID externo, ano igual, sem duração nem idioma: 70/70 → **100**, aprovação automática se não houver rival a menos de 5.
- Forma de busca, ano igual, sem duração: 65,5/70 = 93,57 → **94**, revisão.
- Forma de busca, ano igual, duração dentro de 15%: 90,5/95 = 95,26 → **95**, aprovação automática.
- Forma de busca, sem ano, com duração: 75,5/80 = 94,4 → **94** (teto), revisão.
- Forma de busca, ano ±1, sem duração: 60,55/70 = 86,5 → **87**, revisão.

**Conflitos duros** (nunca automático): `type_mismatch`, `year_mismatch` (|Δ| ≥ 2), `duration_over_50_percent`, `episode_not_in_catalog`, `explicit_id_conflict`. Entrada com intervalo de episódios vai sempre para revisão (`CATALOG_SOURCE_REVIEW_MULTI_EPISODE`).

**Faixas.** ≥ 95, sem conflito e com folga ≥ 5 sobre o segundo: `matched`. Entre 80 e 94, folga < 5 entre candidatos ≥ 80, ou conflito com score ≥ 80: `review`. < 80: `unmatched`, com candidatos guardados e sem item de revisão. **Empate:** score maior primeiro, depois `title_id` em ordem binária.

**Publicação.** Numa transação: `UPDATE … WHERE id = :id AND match_revision = :lida`; substitui os candidatos; enfileira a unidade antiga e a nova. Se a revisão mudou, o resultado é descartado e a oferta continua `pending`. Versão `catalog-match-v1`, determinística. A IA (P2) só sugere desempate dentro de um item de revisão.

## 12. Comparação

**Função pura**, no modelo de `evaluate` de Lists (`crates/scryer-application/src/lists/evaluate.rs:64`):

```rust
pub fn compare(unit: &UnitFacts, possession: &PossessionFacts, offers: &[OfferFacts],
               workflow: &WorkflowFacts, policy: &ComparisonPolicy, now: DateTime<Utc>) -> ComparisonVerdict;
```

**Dimensões.**

| Dimensão | Valores | Fonte dos fatos |
| --- | --- | --- |
| Expectativa | `released`, `unreleased`, `unknown`, `unmonitored` | `monitored`; filme por `movie_availability_decision(…, now)` (`crates/scryer-application/src/acquisition/targets.rs:200`); episódio por `air_date`; data ausente → `unknown` |
| Posse | `present_verified`, `present_unverified`, `absent_confirmed`, `unknown_access` | arquivo primário mapeado e analisado; estado do root; prova de inventário |
| Qualidade | `satisfies`, `inferior`, `insufficient_facts`, `not_applicable` | cutoff do perfil (`crates/scryer-application/src/catalog/workflow/titles.rs:658`) |
| Oferta | `available`, `unknown`, `withdrawn`, `not_matched` | ofertas casadas de todas as fontes |
| Elegibilidade | `permitted_by_config`, `review_required`, `disallowed` | modo da fonte, transporte |
| Workflow | `none`, `active` | `wanted_items` em `grabbed`, `pending_releases` ativos, `download_submissions` ativas (estados exatos fixados na `PSC-26`) |

**Posse.** O estado do root vem da `PSC-21` ou de `library_root_state` (`crates/scryer-application/src/library/scan/title_scan.rs:143`), uma vez por root por passada. `Missing`, `Empty` e erro de leitura (a função devolve `Err`, linhas 149-154) dão `unknown_access` com `CATALOG_SOURCE_COMPARE_ROOT_UNAVAILABLE`. Com root `Populated` e sem arquivo mapeado, `absent_confirmed` exige prova de inventário: uma varredura de biblioteca da faceta (`JobKey::LibraryScanMovies|Series|Anime`) terminada com sucesso depois de o root ficar disponível (`available_since` em `ps_catalog_job_state`). Sem essa prova → `unknown_access` com `CATALOG_SOURCE_COMPARE_INVENTORY_UNVERIFIED`. É uma leitura por faceta por passada.

**Oferta, agregada entre fontes.** `available`: alguma oferta presente de fonte em dia. `unknown`: nenhuma `available`, e alguma presente vem de fonte cuja última tentativa falhou e cujo ativo tem mais de 2 intervalos. `withdrawn`: só ofertas retiradas dentro da retenção. `not_matched`: nenhuma; a linha de comparação sai.

**Elegibilidade.** `permitted_by_config`: alguma oferta `available` de fonte com `acquisition_mode = 'permitted'` e variante `direct_file`. `review_required`: modo permitido, mas só variantes com transporte `unknown`. `disallowed`: os demais (modo desligado, só HLS ou DASH).

**Tabela de decisão** (a primeira linha que vale; a tabela é total):

| # | Condição | `outcome` | Motivo principal |
| --- | --- | --- | --- |
| 1 | faceta desativada | sem linha | pulada (`SETTINGS_FACET_DISABLED`) |
| 2 | posse `unknown_access` | `uncertain` | `…_ROOT_UNAVAILABLE` ou `…_INVENTORY_UNVERIFIED` |
| 3 | expectativa `unmonitored` | `unmonitored` | — |
| 4 | expectativa `unknown` | `uncertain` | `…_EXPECTATION_UNKNOWN` |
| 5 | expectativa `unreleased` | `unreleased` | — |
| 6 | workflow `active` | `in_workflow` | `…_ALREADY_IN_WORKFLOW` |
| 7 | presente, qualidade `satisfies` ou `not_applicable` | `owned` | — |
| 8 | presente, qualidade `inferior` ou `insufficient_facts` | `owned_other_version` | `…_CUTOFF_UNMET` ou `…_FILE_NOT_ANALYZED` |
| 9 | ausente, oferta `available`, `permitted_by_config` | `missing_eligible` | — |
| 10 | ausente, oferta `available`, `review_required` | `review` | `…_TRANSPORT_UNKNOWN` |
| 11 | ausente, oferta `available`, `disallowed` | `missing_available` | `…_ACQUISITION_DISABLED` ou `…_TRANSPORT_UNSUPPORTED` |
| 12 | ausente, oferta `unknown` | `source_unavailable` | `…_SOURCE_STALE` |
| 13 | ausente, oferta `withdrawn` | `missing_no_source` | `…_OFFER_WITHDRAWN` |

Faltante (`missing_*`) só existe com `absent_confirmed`. Unidade `unreleased` fica fora do denominador de completude.

**Fila sem perda.** Enfileirar é idempotente e sobe a revisão de sujeira:
```sql
INSERT INTO ps_catalog_comparison_queue (unit_id, unit_kind, title_id, dirty_revision, enqueued_at)
VALUES (:unit, :kind, :title, 1, :now)
ON CONFLICT (unit_id) DO UPDATE SET dirty_revision = ps_catalog_comparison_queue.dirty_revision + 1;
```
O worker lê `(unit_id, dirty_revision)`, calcula e, numa transação, grava o veredito (só se `input_fingerprint` mudou) e executa `DELETE … WHERE unit_id = :unit AND dirty_revision = :lida`. Se a unidade sujou de novo, ela fica na fila. Quem consome eventos grava o cursor e o enfileiramento na mesma transação.

**Gatilhos.**
- eventos ([seção 13](#13-referências-ao-upstream));
- publicação de casamento (unidade antiga e nova) e decisão de revisão;
- finalização de snapshot;
- **tempo:** `recheck_at` é o mais cedo entre a próxima mudança de disponibilidade, a próxima data de exibição e o prazo em que a fonte fica velha. O job enfileira `recheck_at <= now` em lotes;
- **root:** o job guarda o último estado de cada root em `ps_catalog_job_state` e, quando muda, enfileira por `ps_idx_catalog_comparisons_root`;
- **ajustes da fonte:** mudar o modo de aquisição sobe `settings_revision`; o job reenfileira as unidades das ofertas casadas da fonte em lotes, até `requeued_settings_revision` alcançar;
- **convergência diária:** uma varredura limitada por `evaluated_at` recalcula tudo uma vez por dia, cobrindo mudanças sem evento (perfil, cutoff, versão do avaliador). O cursor é gravado a cada lote.

## 13. Referências ao upstream

| Gatilho | Ofertas (`match_*`) | Candidatos | Comparação e fila | Revisões | Planos |
| --- | --- | --- | --- | --- | --- |
| `TitleDeleted` (`crates/scryer-application/src/catalog/workflow/delete.rs:1210`) | casadas com o título → `pending`, `match_revision + 1` | do título → apagados | linhas e fila do título → apagadas | `resolved` com o título como alvo: intactas, passam a "alvo indisponível" e não se aplicam; `open` com o título entre candidatos → `superseded` | `draft`/`stale` com itens do título → `stale` |
| `TitleAdded`, `TitleUpdated`, `TitleRematched` | casadas com o título, e vivas com `match_key` em qualquer forma de busca do título (`title_search_terms`, inclusive aliases) → `pending` | substituídos no novo casamento | unidades do título → fila | — | itens das unidades → `stale` ao recalcular |
| `MediaFileImported`, `…Deleted`, `…Upgraded`, `…Analyzed`, `ImportCompleted`, `ReleaseGrabbed`, `DownloadFailed` | — | — | unidades do título com linha de comparação → fila | — | idem |
| Episódio removido sem evento; biblioteca ou root removidos | varredura de órfãos → `pending` | apagados | apagados | como `TitleDeleted` | `stale` |
| ID externo novo num título | varredura diária das ofertas `unmatched` vivas | — | — | — | — |

**Cursor de eventos.** Subscriber `catalog_sources.comparison` em `event_subscriber_offsets` (`DomainEventRepository::get_subscriber_offset`/`set_subscriber_offset`, `crates/scryer-application/src/ports.rs:6184-6185`). Gravado só quando avança, na mesma transação do enfileiramento. **Início:** ao criar a primeira fonte, o cursor recebe a maior sequência atual. **Lacuna:** se o cursor ficou abaixo do evento mais antigo retido, ou depois de um restore, as três varreduras (convergência, órfãos e ofertas `unmatched`) recomeçam do início e o cursor pula para a sequência atual.

**Varredura de órfãos.** Diária e após lacuna; lotes de 5 000 por tabela, em ordem de PK, com cursor em `ps_catalog_job_state`. Anti-join por PK contra `titles` e `episodes` para `ps_catalog_offers.matched_*`, candidatos, comparações, itens de plano e alvos de decisões. Não depende de snapshot novo.

## 14. Revisão, evidência e poda

**Evidência.** Todo item de revisão grava `evidence_json` (até 8 KiB) com o que a tela mostrou: título exibido, tipo, ano, temporada, episódio, qualidades e transportes das variantes, contagem de variantes, e até 5 candidatos com `title_id`, nome, ano, unidade, score, faixa e conflitos. Os nomes vêm do catálogo local. Itens de plano gravam `evidence_json` (até 4 KiB) com a oferta e a variante escolhidas. Nada de URL. A evidência não depende de linhas que a poda remove.

**Decisão.**
- **Resolver:** `UPDATE … SET status = 'resolved', … WHERE id = :id AND status = 'open' AND revision = :rev`. Se já existe decisão efetiva para a mesma oferta lógica, ela passa a `replaced` na mesma transação. A oferta viva com a mesma chave e a mesma entrada recebe o casamento (`match_origin = 'operator'`), e as unidades entram na fila.
- **Reabrir:** `resolved → revoked` com `revision` conferida, e novo item `open` com `reopened_from_id`. Se já houver item aberto para a chave → `CATALOG_SOURCE_REVIEW_ALREADY_OPEN`.
- No máximo uma decisão efetiva e um item aberto por oferta lógica, garantidos por `one_effective` e `one_open`. A precedência é única por construção.
- A decisão vale para a oferta lógica enquanto a entrada de casamento for a mesma. Ela não se aplica a alvo indisponível nem a entrada diferente.

**Retenção.**

| Classe | Regra |
| --- | --- |
| Snapshots | ativo + 20 terminais mais novos por fonte |
| Ofertas retiradas | após `history_retention_days` desde `withdrawn_at`, se nenhum item `open` e nenhum item de plano `draft`/`stale` as referencia |
| Variantes fechadas | após `history_retention_days` desde `closed_at`, se nenhum item de plano `draft`/`stale` as referencia e a oferta não está protegida |
| Candidatos | substituídos a cada casamento; saem com a oferta |
| Revisões | `resolved`, `revoked`, `replaced`: para sempre (decisões, limitadas a ações humanas); `superseded`: após retenção; `open`: até fechar |
| Planos | `draft` e `stale` expiram em 24 h; `expired` e `discarded` saem após retenção |
| Comparação e fila | projeção e trabalho; saem quando a unidade perde a última oferta casada |

A poda nunca remove linha referenciada por item `open` ou por plano `draft`/`stale`. As guardas são `NOT EXISTS` servidos por `ps_idx_catalog_review_items_offer` e `ps_idx_catalog_acquisition_plan_items_offer|variant`. **Orçamento:** cada lote de poda de ofertas tem até 200 ofertas, porque cada uma leva em cascata até 64 variantes e 5 candidatos (no máximo 13 800 linhas por lote). Os demais lotes têm 5 000 linhas.

## 15. Exclusão de fonte

**[decisão do dono D3].** Apagar uma fonte apaga todas as linhas `ps_*` dela: snapshots, ofertas, variantes, candidatos e **todas as decisões de revisão daquela fonte**. Nenhum título, arquivo ou linha do upstream é tocado.

1. **Prévia.** Query `catalogSourceDeletionPreview(id)`: contagens de ofertas, variantes, itens abertos, decisões resolvidas e planos afetados, mais `previewToken = blake3(HashDomain::CatalogSourceDeletionPreview, id, url_revision, settings_revision, contagens)`.
2. **Confirmação.** `deleteCatalogSource(id, confirmation, previewToken)` com step-up. Nome digitado diferente → `CATALOG_SOURCE_DELETE_NOT_CONFIRMED`; token diferente do recalculado → `CATALOG_SOURCE_DELETE_PREVIEW_STALE`.
3. **Marcação**, numa transação: `lifecycle_state = 'deleting'`, `enabled = 0`, `next_sync_at = NULL`, ponteiro ativo anulado (as ofertas somem da leitura na hora), `deletion_requested_*`, snapshot `pending` → `discarding` com lease vencido, planos `draft` com itens da fonte → `stale`, evento `CatalogSourceChanged`. Os escritores param: claim, renovação e publicação exigem `lifecycle_state = 'active'`.
4. **Expurgo** (fase do job, retomável, lotes limitados): (a) enfileira as unidades das ofertas casadas da fonte; (b) apaga as revisões; (c) apaga ofertas em lotes de 200 (variantes e candidatos em cascata; itens de plano ficam com `offer_id` nulo e mantêm a evidência); (d) apaga os snapshots; (e) apaga a fonte. O progresso é o próprio conjunto de linhas que resta.
5. O nome continua ocupado até o passo (e) (`CATALOG_SOURCE_NAME_TAKEN`).

**Alternativa:** arquivar, ou seja, ocultar e congelar sem apagar. Preserva as decisões, mas mantém o volume e exige filtro em toda leitura.

## 16. Segredos e observabilidade

**Negar por padrão.** O que é observável (log, evento, erro, fingerprint, `rejections_json`, resposta GraphQL, diagnóstico) sai só destes campos:

| Campo | Formato |
| --- | --- |
| Esquema | `http` ou `https` |
| Host | host canônico, sem userinfo |
| Forma da URL | `xtream_movie`, `xtream_series`, `generic_file`, `unknown` |
| Id público | só no esquema `provider`: 1 a 12 dígitos |
| Extensão | 1 a 8 caracteres `[a-z0-9]` |
| Metadados da entrada | título, grupo, ano, temporada, episódio, duração, qualidade, idiomas, saneados como abaixo |
| Códigos e fatos tipados | código de recusa, status HTTP, contagens, bytes, limites |

Nada é derivado de pedaços da URL bruta: caminho, query, fragmento e userinfo nunca saem nem entram em hash. A URL em claro vive só em memória, no tipo `SecretUrl` (`Debug` e `Display` redigidos), entre o parser e `encrypt_value(…, require_key = true)` (`crates/scryer-infrastructure-crypto/src/config.rs:42`). Sem chave de cifra → `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`.

**Segredo dentro de metadados.** O adaptador extrai os valores sensíveis conhecidos da fonte: userinfo, valores de query e os segmentos de usuário e senha da forma Xtream, da URL da fonte e de cada entrada. Entrada cujo metadado contém um desses valores (4 caracteres ou mais, sem diferenciar maiúsculas) é rejeitada com `CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`. `tvg-id` com valor sensível é tratado como ausente. Segredo com menos de 4 caracteres não é detectável: é risco residual.

**Erros de terceiros.** Classificados uma vez, na fronteira: `OutboundDestinationError` (`crates/scryer-outbound-http/src/lib.rs:1219`), `reqwest::Error::is_*` e status HTTP viram código e fatos. Texto de erro de terceiro nunca é guardado, logado nem emitido. Quando um erro do `reqwest` precisa virar texto interno, usa `without_url()`, como o upstream já faz (`crates/scryer-application/src/integration/workflow/proxies.rs:923`).

**Rede.** Só destino público (`prepare_untrusted_public_http_target`, `crates/scryer-outbound-http/src/lib.rs:1316`). Redirect revalidado a cada salto, no máximo 3, como no runtime de plugins (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`). A requisição não envia cabeçalho de credencial nem cookie, então nada é encaminhado entre origens. `Location` com userinfo é recusado, e `Location` nunca é logado.

**Testes de vazamento** (`PSC-30`): usuário e senha sintéticos em userinfo, query, caminho, fragmento e metadado; formas em maiúsculas, percent-encoded e base64. Nenhuma pode aparecer em log, evento, erro, resposta GraphQL, chave ou fingerprint.

## 17. Códigos, eventos e job

Módulo `crates/scryer-application/src/catalog_sources/refusal.rs`, no formato de `lists/refusal.rs`. Recusas por `AppError::validation_refused` (`crates/scryer-application/src/lib.rs:1363`); fatos por `validation_refused_with_facts`.

**Recusas** (prefixo `CATALOG_SOURCE`):
- **Fonte:** `_NAME_REQUIRED`, `_NAME_TAKEN`, `_LIMIT_REACHED`, `_URL_REQUIRED`, `_URL_INVALID`, `_URL_SCHEME_UNSUPPORTED`, `_URL_EMBEDDED_CREDENTIALS`, `_INTERVAL_INVALID`, `_NETWORK_POLICY_UNSUPPORTED`, `_ACQUISITION_MODE_INVALID`, `_DISABLED`, `_DELETING`, `_ORIGIN_MISMATCH`, `_ENCRYPTION_KEY_UNAVAILABLE`.
- **Destino e leitura:** `_DESTINATION_PRIVATE`, `_DESTINATION_BLOCKED`, `_DESTINATION_UNRESOLVED`, `_REDIRECT_INVALID`, `_REDIRECT_LIMIT_EXCEEDED`, `_FETCH_FAILED` (status como fato), `_FETCH_TIMEOUT`, `_BODY_TOO_LARGE`, `_UPLOAD_TOO_LARGE`.
- **Conteúdo:** `_NOT_M3U`, `_HLS_MANIFEST`, `_LINE_TOO_LONG`, `_TOO_MANY_ENTRIES`, `_TOO_MANY_VARIANTS`, `_IDENTITY_CONFLICTS_EXCEEDED`, `_TRUNCATED`, `_EMPTY`, `_MASS_WITHDRAWAL`.
- **Posse:** `_SYNC_IN_PROGRESS`, `_SYNC_SUPERSEDED`, `_SYNC_LEASE_LOST`, `_SYNC_INTERRUPTED`.
- **Exclusão:** `_DELETE_NOT_CONFIRMED`, `_DELETE_PREVIEW_STALE`.
- **Consulta:** `_PAGE_CURSOR_INVALID`, `_PAGE_CURSOR_STALE`, `_FILTER_UNSUPPORTED`.
- **Revisão:** `_REVIEW_STALE`, `_REVIEW_ALREADY_RESOLVED`, `_REVIEW_ALREADY_OPEN`, `_REVIEW_CANDIDATE_INVALID`, `_REVIEW_BATCH_TOO_LARGE`.
- **Plano:** `_PLAN_SCOPE_EMPTY`, `_PLAN_TOO_LARGE`, `_PLAN_STALE`, `_PLAN_EXPIRED`, `_PLAN_EXECUTION_UNAVAILABLE`.

Faceta desativada reusa `SETTINGS_FACET_DISABLED` (`ensure_facet_enabled`, `crates/scryer-application/src/settings/runtime/general.rs:334`). Não encontrado usa `AppError::NotFound`.

**Motivos gravados** (não são `AppError`):
- entrada (contagens em `rejections_json`): `CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`, `_KIND_UNKNOWN`, `_URL_MISSING`, `_URL_INVALID`, `_URL_SCHEME_UNSUPPORTED`, `_TITLE_MISSING`, `_FIELD_TOO_LONG`, `_DIRECTIVE_MALFORMED`, `_DUPLICATE`, `_SECRET_IN_METADATA`;
- revisão: `CATALOG_SOURCE_REVIEW_AMBIGUOUS`, `_CONFLICT`, `_LOW_CONFIDENCE`, `_EPISODE_UNKNOWN`, `_MULTI_EPISODE`, `_TOO_MANY_CANDIDATES`, `_IDENTITY_CONFLICT`, `_INPUT_CHANGED`, `_TARGET_REMOVED`;
- comparação: `CATALOG_SOURCE_COMPARE_ROOT_UNAVAILABLE`, `_INVENTORY_UNVERIFIED`, `_EXPECTATION_UNKNOWN`, `_FILE_NOT_ANALYZED`, `_CUTOFF_UNMET`, `_ACQUISITION_DISABLED`, `_TRANSPORT_UNSUPPORTED`, `_TRANSPORT_UNKNOWN`, `_ALREADY_IN_WORKFLOW`, `_SOURCE_STALE`, `_OFFER_WITHDRAWN`, `_OFFERS_CAPPED`;
- resultado da tentativa (`last_attempt_outcome`, conjunto fechado): `activated`, `unchanged`, `not_modified`, `failed`, `refused`; o motivo vai em `last_attempt_reason`.

**Eventos** (`DomainEventType`, `crates/scryer-domain/src/lib.rs:5284`). Payloads só com campos permitidos.

| Evento | Payload | Retenção |
| --- | --- | --- |
| `CatalogSourceChanged` | `source_id`, `ConfigurationChangeAction` | `OperationalProjection` |
| `CatalogSourceSnapshotActivated` | `source_id`, `generation`, contagens | `OperationalProjection` |
| `CatalogSourceSyncFailed` | `source_id`, `generation` (opcional), código | `UserFacingHistory` |
| `CatalogSourceComparisonUpdated` | contagem de unidades por `outcome` alterado | `OperationalProjection` |
| `CatalogSourceReviewResolved` | `review_id`, `source_id`, `resolution` | `UserFacingHistory` |

Espelho de Lists (`crates/scryer-application/src/events/retention.rs:67`, `:83`). Visíveis só com `ManageCatalogSettings`. Tentativa sem mudança não gera evento. Tentativa que falha antes do claim grava `last_attempt_*` e gera `CatalogSourceSyncFailed` sem geração.

**Job.** `JobKey::CatalogSourceSync` (`"catalog_source_sync"`), `JobScheduleKind::Interval`, 15 min, atraso inicial de 5 min, `JobCategory::Maintenance`, como `ListSync` (`crates/scryer-application/src/jobs/definitions.rs:469`, `:497`). `has_work` é uma soma de `EXISTS` indexados: lease vencido, fonte vencida, snapshot por finalizar, fonte em exclusão, oferta `pending`, fila não vazia, `recheck_at` vencido, cursor de eventos atrás, varredura diária devida, poda devida. Ordem das fases: recuperar → expurgar exclusões → sincronizar até 5 fontes vencidas (pelo ponto de entrada único) → finalizar → casar até 50 000 ofertas → consumir até 1 000 eventos → reenfileirar por tempo, root e ajustes → comparar até 20 000 unidades → varreduras → podar. Falha de fonte gera `JobExecutionOutcome::warning`, como no `ListSync` (`crates/scryer-application/src/jobs/jobs.rs:2257-2268`).

## 18. Superfície GraphQL do P0

Sem subscription nova: a tela usa `domainEventFeed` e `jobRunEvents`. Paginação por cursor opaco (`first`, `after`), como `indexerErrors` (`crates/scryer-interface-query/src/lib.rs:1208`). A URL nunca sai: só `url: SecretValue { stored }` e `displayHost`.

**Combinações permitidas.** Combinação fora da lista → `CATALOG_SOURCE_FILTER_UNSUPPORTED`. Cada uma tem índice.

| Consulta | Filtros aceitos | Ordem | Índice |
| --- | --- | --- | --- |
| `catalogOffers(sourceId)` | nenhum, ou `titlePrefix` | título | `ps_idx_catalog_offers_by_title` |
| | `matchStatus` | título | `…_by_status` |
| | `kind` | título | `…_by_kind` |
| | `withdrawn: true`, sozinho | geração da retirada, decrescente | `…_withdrawn` |
| `catalogComparisons` | nenhum | `sort_key` | `…_comparisons_sort` |
| | `outcome` | `sort_key` | `…_outcome` |
| | `facet` + `outcome` | `sort_key` | `…_facet` |
| | `libraryId` + `outcome` | `sort_key` | `…_library` |
| | `titleId` | unidade | `…_title` |
| `catalogComparisonSummary` | nenhum, `facet` ou `libraryId` | `GROUP BY outcome` | prefixo dos mesmos índices |
| `catalogReviewItems` | `status` | criação | `…_inbox` |
| | `status` + `sourceId` | criação | `…_source` |
| | `reason` (só abertos) | criação | `…_reason` |
| `catalogAcquisitionPlans` | nenhum, ou `status` | criação | `…_created`, `…_status` |

**Queries:** `catalogSources`, `catalogSource(id)` (com `lastAttempt { at, outcome, reasonCode }`), `catalogSourceSnapshots(sourceId)` (com `finalizing`), `catalogOffers`, `catalogOffer(id)` (variantes visíveis, até 64), `catalogOfferCandidates(offerId)`, `catalogComparisons` (com `evaluatedAt` e `pendingRecalculation`), `catalogComparisonSummary`, `catalogReviewItems` (com evidência), `catalogAcquisitionPlans`, `catalogAcquisitionPlan(id, itemsFirst, itemsAfter)`, `catalogSourceDeletionPreview(id)`.

**Mutations e permissão.**

| Operação | Verificação |
| --- | --- |
| todas as queries | `require_app_permission(ManageCatalogSettings)` (`crates/scryer-interface-core/src/lib.rs:1334`) |
| `syncCatalogSource(id, allowMassWithdrawal)`, `uploadCatalogSourceFile(id, file, allowMassWithdrawal)` | `require_app_permission` |
| `resolveCatalogReviewItem`, `resolveCatalogReviewItems` (até 100), `reopenCatalogReviewItem` | `require_app_permission` |
| `createCatalogAcquisitionPlan`, `revalidateCatalogAcquisitionPlan`, `discardCatalogAcquisitionPlan` | `require_app_permission` |
| `createCatalogSource`, `updateCatalogSource` (URL, intervalo, habilitada, rede) | `require_config_app_permission`, com step-up (`:1346`) |
| `setCatalogSourceAcquisitionMode` | `require_config_app_permission` |
| `deleteCatalogSource(id, confirmation, previewToken)` | `require_config_app_permission` |

O upload usa o escalar `Upload` como o restore de backup (`crates/scryer-interface-system/src/backup.rs:857`), sob o limite de 64 MiB de `/graphql` (`crates/scryer/src/middleware.rs:57`), e passa pelo ponto de entrada único. O arquivo temporário é do `async-graphql`; o PrimeScryer não cria nem apaga arquivo.

## 19. Fronteiras entre crates

| Camada | Conteúdo | Arquivos novos |
| --- | --- | --- |
| `primescryer-m3u` | Lexer com limites; `#EXTM3U`, `#EXTINF`, atributos; detecção de `#EXT-X-*`; forma da URL; `SecretUrl` | `crates/primescryer-m3u/{Cargo.toml, src/{lib,lexer,directive,url_shape,secret_url,limits}.rs, tests/}` |
| `scryer-domain` | Tipos, enums com `as_str`/`parse`, dados dos eventos | `crates/scryer-domain/src/catalog_sources.rs` |
| `scryer-application` | Portas, adaptador, leitura HTTP, chave, saneamento, sync e posse, finalização, casamento, comparador, revisão, plano, reconciliação, exclusão, recusas | `crates/scryer-application/src/catalog_sources/{mod,ports,refusal,null_repositories,adapter,fetch,normalize,offer_key,secrets,sync,finalize,matching,compare,review,plan,reconcile,purge,runtime,public}.rs` |
| `scryer-infrastructure-library` | Store SQL dos dois motores; leitores estreitos do upstream | `crates/scryer-infrastructure-library/src/media/catalog_sources/{mod,sources,snapshots,offers,variants,matches,comparisons,reviews,plans,job_state,purge,library_reader,tests}.rs` |
| `scryer-infrastructure-datastore` | Trilha `ps` (`PSC-17` parte 2) | `src/ps_migrations/{mod,sqlite,postgres,tests}.rs`; SQL em `crates/scryer/src/db/primescryer/` |
| GraphQL | Queries, mutations, tipos, mappers | `crates/scryer-interface-query/src/catalog_sources.rs`, `crates/scryer-interface/src/mutation/catalog_sources.rs`, `crates/scryer-interface-media-types/src/types/catalog_sources.rs`, `crates/scryer-interface-media/src/mappers/catalog_sources.rs` |

**Porta do adaptador** (esboço; comporta o Xtream do P1):

```rust
#[async_trait] pub trait CatalogSourceAdapter: Send + Sync {
    fn adapter(&self) -> CatalogSourceAdapterKind;
    async fn open(&self, input: CatalogSourceInput) -> AppResult<Box<dyn CatalogEntryStream>>;
}
#[async_trait] pub trait CatalogEntryStream: Send {
    async fn next_batch(&mut self, max: usize) -> AppResult<Option<Vec<CatalogEntry>>>;
    fn counters(&self) -> &EntryCounters;
    fn sensitive_values(&self) -> &SensitiveValues; // for sanitizing only; never serialized
}
```

**Pontos em arquivos existentes** (dono único durante a tarefa indicada):

| Arquivo | Ponto | Mudança | Tarefa |
| --- | --- | --- | --- |
| `Cargo.toml` (raiz), `Cargo.lock` | `members`, linhas 2-44 | `crates/primescryer-m3u` | PSC-24 |
| `crates/scryer-application/Cargo.toml` | `[dependencies]`, `:32` | `primescryer-m3u` | PSC-24 |
| `crates/scryer-domain/src/lib.rs` | `:9`, `:13` | `pub mod catalog_sources; pub use …` | PSC-24 |
| `crates/scryer-application/src/lib.rs` | `:119` | `pub mod catalog_sources;` | PSC-24 |
| `crates/scryer-application/src/helpers.rs` | `HashDomain` `:351-404`, `as_str` `:407` | 7 variantes ([seção 10](#10-chave-de-oferta-e-variantes)) | PSC-24 |
| `crates/scryer-domain/src/lib.rs` | `DomainEventType` `:5284`, `as_str`, `parse`, `DomainEventPayload` `:6503`, `event_type` `:6581` | 5 variantes | PSC-25 |
| `crates/scryer-application/src/events/retention.rs`, `events/activity_api.rs:428-431` | match e visibilidade | 5 variantes | PSC-25 |
| `crates/scryer-application/src/jobs/definitions.rs` | `JobKey` `:172` e os `match` | `CatalogSourceSync` | PSC-25 |
| `crates/scryer-application/src/jobs/jobs.rs` | `:1375-1400`, `:1969`, `:2257` | braços novos | PSC-25 |
| `crates/scryer-application/src/acquisition/workflow/task_runner.rs` | `:6835`, `:7288` | agendamento | PSC-25 |
| `crates/scryer-application/src/services/bundles.rs`, `builder.rs` | `:259`, `:301`, `:506`; `:709` | serviços e store | PSC-25 |
| `crates/scryer-infrastructure-library/src/media/mod.rs` | `:7` | `pub mod catalog_sources;` | PSC-25 |
| `crates/scryer-infrastructure-runtime/src/assembly.rs` | `:1776`, `:1911` | store | PSC-25 |
| `crates/scryer-interface-media-types/src/types/jobs.rs`, `schema_values.rs` | `:8`; `:784`, `:1000`, `:1076` | valores novos | PSC-25 |
| `crates/scryer-infrastructure-datastore/src/lib.rs` | `:3` | `pub mod ps_migrations;` | PSC-17 p2 |
| `crates/scryer-infrastructure-datastore/src/{sqlite,postgres}/services.rs` | após `:276-285`; após `:83-91` | trilha `ps` | PSC-17 p2 |
| `crates/scryer-application/src/security/backup_bundle.rs` | `BACKUP_TABLE_CATALOG` após `:405`; `validate_restore_manifest_table_set` `:1532-1567` | bloco `ps_*`; aceitar `ps_*` ausente | PSC-17 p2 |
| `crates/scryer-interface-query/src/lib.rs`, `crates/scryer-interface/src/mutation/mod.rs` | `:24`, `:1071-1085`; `:8`, `:29-56` | roots | PSC-28 |
| `crates/scryer-interface-media-types/src/types/mod.rs`, `crates/scryer-interface-media/src/mappers/mod.rs` | `:10`, `:35`; `:42`, `:54` | módulos | PSC-28 |
| `api/graphql/schema.graphql` | gerado | regenerado no CI | PSC-28 |
| web (`queries.ts`, `mutations.ts`, `routing.ts`, `types.ts`, `root-sidebar.tsx`, `root-page-shell.tsx`, 14 locales) | — | telas | PSC-29 |
| `crates/scryer/tests/integration_graphql.rs` | `:50` | `mod catalog_sources;` | PSC-30 |

A versão 1 previa mudar `url_redaction.rs`. A versão 2 não precisa: nenhuma URL chega a log ou erro, então a redação por nomes deixa de ser a garantia.

## 20. Plano de corte em tarefas

Regra: duas tarefas simultâneas nunca tocam o mesmo arquivo. `PSC-24` cria o módulo `catalog_sources` com todos os submódulos declarados (vazios onde outra tarefa vai trabalhar) e `ports.rs`, `null_repositories.rs` e `refusal.rs` completos. `PSC-25` faz o mesmo no store. Mudança de porta ou de código passa pelo coordenador.

| Tarefa | Pode tocar | Depende de | O CI precisa provar |
| --- | --- | --- | --- |
| **PSC-17 p2** | `ps_migrations/*`, `db/primescryer/*/0001_catalog_sources.sql`, `datastore/src/lib.rs`, os dois `services.rs`, `backup_bundle.rs` | PSC-16 v2 aprovado | instalação, upgrade, convivência com migration do upstream, ledger adulterado, guardas estáticas (só `ps_*`, PK `NOT NULL`, sem ciclo de FK), catálogo de backup, restore sem `ps_*`, mesmas colunas e índices nos dois motores |
| **PSC-24** | `primescryer-m3u/**`, `Cargo.toml`, `Cargo.lock`, `scryer-application/Cargo.toml`, `domain/catalog_sources.rs`, `domain/lib.rs:9,13`, `application/lib.rs:119`, `helpers.rs`, `catalog_sources/{mod,ports,refusal,null_repositories,adapter,fetch,normalize,offer_key,secrets}.rs` e stubs | PSC-16 | parser com limites e sem pânico (testes de propriedade); casos de aceite da chave ([seção 10](#10-chave-de-oferta-e-variantes)); SSRF com código; saneamento de segredo em metadado; zero vazamento nas formas sintéticas |
| **PSC-25** | `catalog_sources/{sync,finalize,runtime,public}.rs`, store `{mod,sources,snapshots,offers,variants,job_state,tests}.rs` e stubs, `media/mod.rs`, `assembly.rs`, `bundles.rs`, `builder.rs`, `definitions.rs`, `jobs.rs`, `task_runner.rs`, `domain/lib.rs` (eventos), `retention.rs`, `activity_api.rs`, `types/jobs.rs`, `schema_values.rs` | PSC-17 p2, PSC-24 | segunda ingestão igual: zero escritas de linha e zero eventos; claim concorrente (job × upload): um vence; lease vencido é descartado e o escritor atrasado falha; publicação recusa base mudada; descarte retomável entre lotes; leitura durante o estágio não vê a geração pendente; tick ocioso sem escrita; os dois motores; EXPLAIN das consultas da [seção 7](#7-regras-de-consulta) usa os índices previstos |
| **PSC-26** | `catalog_sources/{matching,compare,reconcile}.rs`, store `{matches,comparisons,library_reader}.rs` | PSC-25 (o núcleo puro pode começar após PSC-24) | uma linha da tabela de decisão por teste, inclusive root ilegível e expectativa desconhecida = `uncertain`; exemplos de fronteira do score; homônimos de anos diferentes; publicação com `match_revision` velho descartada; a fila não perde sujeira concorrente; efeitos da [seção 13](#13-referências-ao-upstream) por evento; sem consulta por item |
| **PSC-27** | `catalog_sources/review.rs`, store `reviews.rs` | PSC-26 | decisão imutável; reabrir cria item; precedência única; entrada mudada não herda decisão; evidência sobrevive à poda |
| **PSC-28** | 4 arquivos de interface, roots, `types/mod.rs`, `mappers/mod.rs`, `schema.graphql`, `catalog_sources/{plan,purge}.rs`, store `{plans,purge}.rs` | PSC-25, 26 e 27 | combinações recusadas com código; cursor obsoleto; permissão por operação; URL nunca na resposta; plano `stale` após snapshot; exclusão em etapas com prévia |
| **PSC-29** | web e 14 locales | PSC-28 | `check:i18n`, testes de locale, tradução por código |
| **PSC-30** | testes de integração | todas | 20 a 50 mil ofertas, com tempo e pico de memória; varredura de vazamento; reimportação idempotente; paridade SQLite e PostgreSQL |

`PSC-17 p2` e `PSC-24` rodam juntas. O núcleo puro da `PSC-26` pode correr com a `PSC-25`, sem tocar arquivos dela. O resto é sequencial. Testes com PostgreSQL real e EXPLAIN dependem do CI do fork (`.github/` é do dono).

## 21. Respostas às perguntas do PSC-17

1. **`ValidateOnly`:** reusar `DATASTORE_DATABASE_MIGRATION_CHECK_FAILED` (`crates/scryer-infrastructure-datastore/src/error_reasons.rs:4`) com o fato `migration_track = "primescryer"`.
2. **FK:** nenhuma para o upstream; FK só entre `ps_*`; nenhum ciclo de FK entre tabelas exportadas; a trilha nunca reconstrói pai `ps_*` sem tratar as filhas; sem `CHECK` em enumeração aberta.
3. **Backup:** as dez tabelas `ps_catalog_*` de dados como `Export`; `ps_catalog_job_state` como `ResetOnRestore`; `ps_schema_migrations` como `Ignore`. `validate_restore_manifest_table_set` (`backup_bundle.rs:1532-1567`) precisa aceitar `ps_*` ausente, senão um bundle antigo não restaura.
4. **Dono único:** a `PSC-17 p2` é dona de `ps_migrations/`, `db/primescryer/`, da linha em `datastore/src/lib.rs`, das chamadas nos dois `services.rs` e do bloco `ps_*` com a regra de restore. Depois, o coordenador atribui cada migration `ps` nova, uma por vez.

## 22. Decisões do dono

Estado de todas: **pendente de aprovação do dono**. A coluna "Recomendação" é a deste documento.

| # | Decisão | Alternativas | Recomendação |
| --- | --- | --- | --- |
| D1 | FK das tabelas `ps_*` para o upstream | (a) nenhuma, com eventos, varreduras e leitores que tratam alvo ausente; (b) `CASCADE`; (c) FK sem ação | (a). (b) apaga dados do fork numa reconstrução do upstream; (c) faz a exclusão de título do upstream falhar. |
| D2 | Poda (só linhas de banco) | (a) regras da [seção 14](#14-revisão-evidência-e-poda), com guardas para revisão aberta e plano vivo, e decisões para sempre; (b) guardar tudo | (a). |
| D3 | Apagar fonte | (a) exclusão em etapas que **apaga as decisões de revisão da fonte** junto com ofertas e snapshots, com prévia, token e nome digitado; (b) arquivar: ocultar e congelar, preservando as decisões | (a) no P0, por volume e simplicidade. Escolher (b) se as decisões humanas devem sobreviver à fonte. |
| D4 | Identidade da oferta | (a) `(fonte, tipo, discriminador)`: id do provedor qualificado pelo host quando a URL o dá sem credencial, senão tupla normalizada com `tvg-id`; entradas iguais são variantes; versão `1` gravada; (b) só tupla normalizada, sem id do provedor | (a). Mudar depois troca a identidade de todas as ofertas e exige `key_version` nova com migração de chaves. |

## 23. Histórico de revisão

Revisão independente da versão 1 (14 achados). Cada um foi conferido no código e no texto antes da decisão.

| # | Gravidade | Achado | Decisão | O que mudou e onde |
| --- | --- | --- | --- | --- |
| 1 | Bloqueante | Exclusão de fonte sem ordem nem efeitos | Aceito | §15: etapas (`deleting`, prévia com token, expurgo em lotes); `lifecycle_state`; D3 diz que as decisões são apagadas e oferece arquivar |
| 2 | Bloqueante | Geração pendente sem dono | Aceito | §8: ponto de entrada único, claim com base e revisão, `owner_token` e lease, renovação com verificação, recuperação só de lease vencido, estado `discarding` |
| 3 | Bloqueante | Leitores misturam gerações | Aceito | §7: ponteiro e linhas na mesma instrução, intervalo semiaberto, cursor com geração; entrada de casamento imutável e `match_revision` (§9 a §11) |
| 4 | Importante | Rollback sem limite | Aceito | §8: descarte em lotes por `(source_id, geração, id)`, ordem fixa, retomável; publicação de custo fixo (fechamentos feitos no estágio) |
| 5 | Importante | Invariantes de DDL incompletas | Aceito | FK composta variante → oferta; índices únicos de linha viva; faixas e `bigint`; datas de largura fixa; `COLLATE "C"`; invariantes da camada de escrita (§3) |
| 6 | Importante | Índices não cobrem as consultas | Aceito | §18 restringe filtros a combinações indexadas; índices novos; predicados literais (§3). EXPLAIN nos dois motores vira critério do CI (§20); não foi rodado aqui |
| 7 | Bloqueante | Chave troca de dono | Aceito | §10: chave por entrada, sem degraus de unicidade nem ordinal; host como namespace; variantes; decisão presa à entrada de casamento |
| 8 | Bloqueante | Redação por lista não garante segredo | Aceito | §16: negar por padrão, campos permitidos, rejeição de metadado com segredo, erros sem texto de terceiro, nada encaminhado entre origens; ADR 0004 |
| 9 | Importante | Unicidade conflita com streaming | Aceito | §8 e §10: chave sem lookahead; validadores HTTP presos a `url_revision`; limitação de completude declarada |
| 10 | Importante | Busca de candidatos sem limite | Aceito | §11: leitor estreito com K + 1, sem faixa relaxada, IDs externos por `title_external_ids`, teto, aritmética inteira e exemplos de fronteira |
| 11 | Bloqueante | Fila perde invalidações; ausência sem prova | Aceito | §12: prova de inventário, tabela de decisão total, `dirty_revision`, `recheck_at`, estado de root, convergência diária |
| 12 | Importante | Referências ao upstream sem ciclo de vida | Aceito | §13: efeito por evento e tabela, cursor com início e lacuna, varredura de órfãos independente de snapshot |
| 13 | Bloqueante | Poda destrói a evidência revisada | Aceito | §14: `evidence_json`, decisão imutável, `revoked`/`replaced`, índices de precedência, guardas de poda e orçamento com cascata |
| 14 | Menor | Contratos e status divergentes | Aceito | `last_attempt_*` na fonte; tabela de permissão por operação (§18), alinhada ao ADR 0004; status único "pendente" na §22 |

Achado da `PSC-17` parte 2 (aplicado): ciclo de FK entre `ps_catalog_sources` e `ps_catalog_source_snapshots`. A FK do ponteiro saiu; ficaram o `CHECK` de nulidade conjunta, o índice `one_active` e a troca de estados e ponteiro numa transação (§5, §8).

Observado e não tratado (fora do escopo): `find_titles_by_lookup_key_shapes_batch` do store de títulos agrupa o resultado com custo quadrático (`crates/scryer-infrastructure-library/src/media/titles/store.rs:2383-2413`).
