# PrimeScryer — Modelo de domínio do P0

- **Versão 3**, 2026-12-18. Substitui a versão 2 (commits `417e2fdcf` a `c63eecf26`), reprovada na segunda revisão independente. A versão 3 corta o escopo até o modelo ficar correto por construção. A [seção 16](#16-histórico-de-revisão) diz o destino de cada bloqueante.
- **Base:** commit `dcfbc6c72` (Scryer 0.23.3). **Tarefa:** `PSC-16`. Nada aqui vira migration antes da aprovação do dono.
- **Evidência:** todo `caminho:linha` foi conferido no commit base. **[I]** marca inferência a confirmar na tarefa indicada.

## 1. Visão

Fonte M3U (URL pública ou upload) → snapshot → ofertas do snapshot ativo → comparação com o catálogo local → decisão do operador → plano de aquisição em dry-run. **O P0 termina no dry-run: nada é baixado e nada do usuário é apagado.** As únicas linhas que o PrimeScryer apaga são as suas próprias, em tabelas `ps_*`.

Regras fixas:
1. Crescer por adição: nenhuma tabela do upstream muda; tabelas novas têm prefixo `ps_` e trilha própria de migrations ([ADR 0001](adr/0001-crescer-por-adicao-e-trilha-ps.md)).
2. Sem FK para tabela do upstream e sem ciclo de FK entre tabelas `ps_*`. O ordenador do backup recusa ciclo (`crates/scryer-infrastructure-runtime/src/sqlite_backup.rs:427`).
3. Nenhuma URL de oferta é persistida, nem algo derivado dela ([seção 10](#10-segredos-e-rede)).
4. Permissão `AppPermission::ManageCatalogSettings` (`crates/scryer-domain/src/lib.rs:448`). Área `catalog_sources`, job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`.
5. O casamento usa só o catálogo local. Metadados externos só pelo SMG, e o P0 não os usa.

## 2. Premissa de instância única

O Scryer é instância única por banco, por desenho do upstream: "Scryer is intentionally single-instance" (`crates/scryer-application/src/services/guards.rs:324`), e as travas de runtime "não coordenam processos separados nem réplicas" (`crates/scryer-application/src/services/runtime.rs:47-50`). Na partida, o upstream reconcilia execuções interrompidas antes de ligar os pollers (`crates/scryer/src/main.rs:2155-2172`; pollers a partir de `:2453`).

**A premissa não é imposta.** Só o tray do macOS toma um `flock` (`crates/scryer/src/tray/macos.rs:193-214`). O P0 não acrescenta trava entre processos, porque o modelo já não publica nada errado se dois processos dividirem o banco:
- o índice único `one_building` impede dois snapshots em montagem na mesma fonte, em qualquer processo;
- todo lote, ativação e terminal da montagem confirma `status = 'building'` sob a trava da fonte. Se a recuperação de outro processo virou o snapshot em `failed`, o lote seguinte afeta 0 linhas e a sincronização para;
- todo lote de comparação confirma `comparison_run` sob a mesma trava.

Pior caso com dois processos: uma sincronização ou uma comparação perdida, nunca uma publicação errada.

**Trava da fonte** = início de toda transação que escreve nas tabelas da fonte. No PostgreSQL, `SELECT … FROM ps_catalog_sources WHERE id = :id FOR UPDATE`. No SQLite, o escritor único da transação, como Lists já faz (`crates/scryer-infrastructure-library/src/media/lists/subscriptions.rs:326-333`). O modo `BEGIN` do SQLite em `run_in_transaction` é confirmado na `PSC-25` **[I]**. Ordem única: fonte, depois snapshot, depois linhas filhas.

## 3. Tabelas

| Tabela | O que guarda | Cardinalidade | Retenção | Backup |
| --- | --- | --- | --- | --- |
| `ps_catalog_sources` | Configuração, URL cifrada, agenda, último resultado, arquivamento | ≤ 100, contando as arquivadas | para sempre (sem exclusão no P0) | Export |
| `ps_catalog_source_snapshots` | Uma sincronização: estado, contagens, estado da comparação, resumo do veredito | ≤ 30 por fonte, mais o `building` | resumos dos 30 mais recentes por fonte | Export |
| `ps_catalog_offers` | Entradas aceitas de **um** snapshot, só campos textuais | ≤ 500 000 por snapshot | só o snapshot ativo; as demais apagadas em lotes | Export |
| `ps_catalog_matches` | Veredito por oferta do snapshot ativo, com até 5 candidatos | 1 por oferta | morre com a oferta (`CASCADE`, em lotes de 5 000) | Export |
| `ps_catalog_review_decisions` | Decisão do operador por `(fonte, offer_key)` | 1 por chave | para sempre | Export |

O ledger `ps_schema_migrations` é `Ignore`. Não há tabela de estado de job, fila, candidatos, variantes nem plano.

**Convenções.** IDs `TEXT` com UUID da aplicação. Datas: no SQLite, `TEXT` UTC de largura fixa `YYYY-MM-DDTHH:MM:SS.sssZ` (`crates/scryer/src/db/baselines/0341_baseline.sql:2550`); no PostgreSQL, `timestamptz`. A aplicação trunca para milissegundos nos dois motores. Contagens e gerações são `INTEGER` no SQLite e `bigint` no PostgreSQL. Booleanos são `0/1` nos dois motores (`smallint` no PostgreSQL), então o SQL dos predicados é o mesmo. Limites de texto contam caracteres (`length` nos dois motores). Limites de JSON contam bytes UTF-8 (`length(CAST(x AS BLOB))` no SQLite, `octet_length` no PostgreSQL). Enumeração aberta não tem `CHECK`, porque mudar `CHECK` no SQLite reconstrói a tabela (`crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262`). Predicado de estado em SQL é sempre literal: o SQLite só usa índice parcial quando a consulta repete o literal.

## 4. DDL — SQLite (`crates/scryer/src/db/primescryer/sqlite/0001_catalog_sources.sql`)

```sql
CREATE TABLE ps_catalog_sources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120),
    adapter TEXT NOT NULL, origin TEXT NOT NULL,          -- 'm3u'; 'url' | 'upload'
    url_encrypted TEXT, url_revision INTEGER NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy TEXT NOT NULL DEFAULT 'public_only',
    sync_interval_seconds INTEGER NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at TEXT,
    last_generation INTEGER NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    last_sync_at TEXT, last_sync_outcome TEXT, last_sync_reason TEXT, last_sync_generation INTEGER,
    last_sync_entries_accepted INTEGER CHECK (last_sync_entries_accepted >= 0),
    last_sync_entries_rejected INTEGER CHECK (last_sync_entries_rejected >= 0),
    archived_at TEXT, archived_by_user_id TEXT, created_by_user_id TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    CHECK (archived_at IS NULL OR (enabled = 0 AND next_sync_at IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    trigger_source TEXT NOT NULL,                        -- 'schedule' | 'manual' | 'upload'
    status TEXT NOT NULL,                                -- 'building' | 'active' | 'superseded' | 'failed'
    failure_reason TEXT,
    url_revision INTEGER NOT NULL CHECK (url_revision >= 0),
    entries_read INTEGER NOT NULL DEFAULT 0 CHECK (entries_read >= 0), entries_accepted INTEGER NOT NULL DEFAULT 0 CHECK (entries_accepted >= 0),
    entries_rejected INTEGER NOT NULL DEFAULT 0 CHECK (entries_rejected >= 0), rejections_json TEXT NOT NULL DEFAULT '{}' CHECK (length(CAST(rejections_json AS BLOB)) <= 4096),
    duplicate_entries INTEGER NOT NULL DEFAULT 0 CHECK (duplicate_entries >= 0), bytes_read INTEGER NOT NULL DEFAULT 0 CHECK (bytes_read >= 0),
    content_fingerprint TEXT,
    comparison_status TEXT NOT NULL DEFAULT 'pending',   -- 'pending' | 'running' | 'complete' | 'failed'
    comparison_run INTEGER NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor INTEGER CHECK (comparison_cursor >= 0),
    comparison_policy_version TEXT, comparison_failure_reason TEXT, comparison_completed_at TEXT,
    owned_count INTEGER NOT NULL DEFAULT 0 CHECK (owned_count >= 0), missing_count INTEGER NOT NULL DEFAULT 0 CHECK (missing_count >= 0),
    version_differs_count INTEGER NOT NULL DEFAULT 0 CHECK (version_differs_count >= 0), not_in_catalog_count INTEGER NOT NULL DEFAULT 0 CHECK (not_in_catalog_count >= 0),
    uncertain_count INTEGER NOT NULL DEFAULT 0 CHECK (uncertain_count >= 0),
    offers_purged_at TEXT, started_at TEXT NOT NULL, completed_at TEXT, activated_at TEXT, superseded_at TEXT,
    UNIQUE (source_id, generation),
    UNIQUE (id, source_id)
);
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_active
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'active';
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_building
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'building';
CREATE INDEX ps_idx_catalog_snapshots_to_purge ON ps_catalog_source_snapshots (source_id, generation)
    WHERE offers_purged_at IS NULL AND status IN ('superseded', 'failed');

CREATE TABLE ps_catalog_offers (
    id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL, source_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 500000),
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),
    key_version INTEGER NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    duplicate_ordinal INTEGER NOT NULL CHECK (duplicate_ordinal BETWEEN 1 AND 64),
    kind TEXT NOT NULL,                                  -- 'movie' | 'episode' | 'unknown'
    title_raw TEXT NOT NULL CHECK (length(title_raw) BETWEEN 1 AND 512),
    title_normalized TEXT NOT NULL CHECK (length(title_normalized) <= 512),
    year INTEGER CHECK (year BETWEEN 1870 AND 2200),
    season_number INTEGER CHECK (season_number BETWEEN 0 AND 9999), episode_number INTEGER CHECK (episode_number BETWEEN 0 AND 99999),
    group_title TEXT CHECK (length(group_title) <= 256), tvg_id TEXT CHECK (length(tvg_id) <= 128),
    tvg_name TEXT CHECK (length(tvg_name) <= 512),
    resolution TEXT, video_codec TEXT,                   -- '480p'…'2160p'; 'h264' | 'hevc' | 'av1' | …
    audio_hints_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(audio_hints_json AS BLOB)) <= 512),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL,
    sort_key TEXT NOT NULL,                              -- copy of ps_catalog_offers.title_normalized
    verdict TEXT NOT NULL,                               -- 'owned' | 'missing' | 'version_differs' | 'not_in_catalog' | 'uncertain'
    reason_code TEXT,
    confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id TEXT, target_episode_id TEXT,
    target_name TEXT CHECK (length(target_name) <= 512),
    candidates_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(candidates_json AS BLOB)) <= 4096),
    decision TEXT,                                       -- applied: 'accept' | 'reject' | 'ignore'
    in_plan INTEGER NOT NULL CHECK (in_plan IN (0, 1)), in_review INTEGER NOT NULL CHECK (in_review IN (0, 1)),
    policy_version TEXT NOT NULL, computed_at TEXT NOT NULL,
    FOREIGN KEY (offer_id, snapshot_id) REFERENCES ps_catalog_offers (id, snapshot_id) ON DELETE CASCADE,
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL),
    CHECK (in_plan = 0 OR in_review = 0)
);
CREATE INDEX ps_idx_catalog_matches_verdict ON ps_catalog_matches (snapshot_id, verdict, sort_key, offer_id);
CREATE INDEX ps_idx_catalog_matches_plan ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_plan = 1;
CREATE INDEX ps_idx_catalog_matches_review ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_review = 1;

CREATE TABLE ps_catalog_review_decisions (
    source_id TEXT NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),
    key_version INTEGER NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    decision TEXT NOT NULL,                              -- 'accept' | 'reject' | 'ignore'
    target_title_id TEXT, target_episode_id TEXT,
    target_name TEXT CHECK (length(target_name) <= 512),
    offer_title TEXT NOT NULL CHECK (length(offer_title) <= 512),
    decided_by_user_id TEXT NOT NULL, decided_at TEXT NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
```

## 5. DDL — PostgreSQL (`crates/scryer/src/db/primescryer/postgres/0001_catalog_sources.sql`)

Mesmas tabelas, colunas, `CHECK`, FKs e índices da seção 4. Só os tipos mudam: `timestamptz`, `bigint` e `smallint`, e `COLLATE "C"` nas colunas de texto usadas em ordenação ou cursor. O `COLLATE "C"` compara bytes como o SQLite.

```sql
CREATE TABLE ps_catalog_sources (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    name text COLLATE "C" NOT NULL CHECK (length(name) BETWEEN 1 AND 120),
    adapter text NOT NULL, origin text NOT NULL,
    url_encrypted text, url_revision bigint NOT NULL DEFAULT 0 CHECK (url_revision >= 0),
    enabled smallint NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    network_policy text NOT NULL DEFAULT 'public_only',
    sync_interval_seconds integer NOT NULL DEFAULT 86400 CHECK (sync_interval_seconds BETWEEN 3600 AND 2592000),
    next_sync_at timestamptz,
    last_generation bigint NOT NULL DEFAULT 0 CHECK (last_generation >= 0),
    last_sync_at timestamptz, last_sync_outcome text, last_sync_reason text, last_sync_generation bigint,
    last_sync_entries_accepted bigint CHECK (last_sync_entries_accepted >= 0),
    last_sync_entries_rejected bigint CHECK (last_sync_entries_rejected >= 0),
    archived_at timestamptz, archived_by_user_id text, created_by_user_id text,
    created_at timestamptz NOT NULL, updated_at timestamptz NOT NULL,
    CHECK (archived_at IS NULL OR (enabled = 0 AND next_sync_at IS NULL))
);
CREATE UNIQUE INDEX ps_idx_catalog_sources_name ON ps_catalog_sources (name);
CREATE INDEX ps_idx_catalog_sources_due ON ps_catalog_sources (next_sync_at, id)
    WHERE enabled = 1 AND next_sync_at IS NOT NULL;

CREATE TABLE ps_catalog_source_snapshots (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation >= 1),
    trigger_source text NOT NULL,
    status text NOT NULL,
    failure_reason text,
    url_revision bigint NOT NULL CHECK (url_revision >= 0),
    entries_read bigint NOT NULL DEFAULT 0 CHECK (entries_read >= 0), entries_accepted bigint NOT NULL DEFAULT 0 CHECK (entries_accepted >= 0),
    entries_rejected bigint NOT NULL DEFAULT 0 CHECK (entries_rejected >= 0), rejections_json text NOT NULL DEFAULT '{}' CHECK (octet_length(rejections_json) <= 4096),
    duplicate_entries bigint NOT NULL DEFAULT 0 CHECK (duplicate_entries >= 0), bytes_read bigint NOT NULL DEFAULT 0 CHECK (bytes_read >= 0),
    content_fingerprint text,
    comparison_status text NOT NULL DEFAULT 'pending',
    comparison_run bigint NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor bigint CHECK (comparison_cursor >= 0),
    comparison_policy_version text, comparison_failure_reason text, comparison_completed_at timestamptz,
    owned_count bigint NOT NULL DEFAULT 0 CHECK (owned_count >= 0), missing_count bigint NOT NULL DEFAULT 0 CHECK (missing_count >= 0),
    version_differs_count bigint NOT NULL DEFAULT 0 CHECK (version_differs_count >= 0), not_in_catalog_count bigint NOT NULL DEFAULT 0 CHECK (not_in_catalog_count >= 0),
    uncertain_count bigint NOT NULL DEFAULT 0 CHECK (uncertain_count >= 0),
    offers_purged_at timestamptz, started_at timestamptz NOT NULL, completed_at timestamptz,
    activated_at timestamptz, superseded_at timestamptz,
    UNIQUE (source_id, generation),
    UNIQUE (id, source_id)
);
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_active
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'active';
CREATE UNIQUE INDEX ps_idx_catalog_snapshots_one_building
    ON ps_catalog_source_snapshots (source_id) WHERE status = 'building';
CREATE INDEX ps_idx_catalog_snapshots_to_purge ON ps_catalog_source_snapshots (source_id, generation)
    WHERE offers_purged_at IS NULL AND status IN ('superseded', 'failed');

CREATE TABLE ps_catalog_offers (
    id text COLLATE "C" PRIMARY KEY NOT NULL,
    snapshot_id text COLLATE "C" NOT NULL, source_id text COLLATE "C" NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal BETWEEN 1 AND 500000),
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    key_version integer NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    duplicate_ordinal integer NOT NULL CHECK (duplicate_ordinal BETWEEN 1 AND 64),
    kind text NOT NULL,
    title_raw text NOT NULL CHECK (length(title_raw) BETWEEN 1 AND 512),
    title_normalized text COLLATE "C" NOT NULL CHECK (length(title_normalized) <= 512),
    year integer CHECK (year BETWEEN 1870 AND 2200),
    season_number integer CHECK (season_number BETWEEN 0 AND 9999), episode_number integer CHECK (episode_number BETWEEN 0 AND 99999),
    group_title text CHECK (length(group_title) <= 256), tvg_id text CHECK (length(tvg_id) <= 128),
    tvg_name text CHECK (length(tvg_name) <= 512),
    resolution text, video_codec text,
    audio_hints_json text NOT NULL DEFAULT '[]' CHECK (octet_length(audio_hints_json) <= 512),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id text COLLATE "C" PRIMARY KEY NOT NULL,
    snapshot_id text COLLATE "C" NOT NULL,
    sort_key text COLLATE "C" NOT NULL,
    verdict text COLLATE "C" NOT NULL,
    reason_code text,
    confidence smallint NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id text, target_episode_id text,
    target_name text CHECK (length(target_name) <= 512),
    candidates_json text NOT NULL DEFAULT '[]' CHECK (octet_length(candidates_json) <= 4096),
    decision text,
    in_plan smallint NOT NULL CHECK (in_plan IN (0, 1)), in_review smallint NOT NULL CHECK (in_review IN (0, 1)),
    policy_version text NOT NULL, computed_at timestamptz NOT NULL,
    FOREIGN KEY (offer_id, snapshot_id) REFERENCES ps_catalog_offers (id, snapshot_id) ON DELETE CASCADE,
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL),
    CHECK (in_plan = 0 OR in_review = 0)
);
CREATE INDEX ps_idx_catalog_matches_verdict ON ps_catalog_matches (snapshot_id, verdict, sort_key, offer_id);
CREATE INDEX ps_idx_catalog_matches_plan ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_plan = 1;
CREATE INDEX ps_idx_catalog_matches_review ON ps_catalog_matches (snapshot_id, sort_key, offer_id) WHERE in_review = 1;

CREATE TABLE ps_catalog_review_decisions (
    source_id text COLLATE "C" NOT NULL REFERENCES ps_catalog_sources (id) ON DELETE CASCADE,
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    key_version integer NOT NULL CHECK (key_version BETWEEN 1 AND 100),
    decision text NOT NULL,
    target_title_id text, target_episode_id text,
    target_name text CHECK (length(target_name) <= 512),
    offer_title text NOT NULL CHECK (length(offer_title) <= 512),
    decided_by_user_id text NOT NULL, decided_at timestamptz NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
```

**Grafo de FKs:** snapshots → fontes, ofertas → snapshots, comparações → ofertas, decisões → fontes. Não há ciclo nem autorreferência, e nenhuma FK aponta para o upstream. O `CASCADE` a partir da fonte nunca dispara no P0, porque não há exclusão de fonte.

## 6. Índices e a consulta que cada um serve

| Índice | Consulta |
| --- | --- |
| `sources_name` (único) | listar fontes por nome (≤ 100 linhas); unicidade do nome |
| `sources_due` | tick do job: `WHERE enabled = 1 AND next_sync_at IS NOT NULL AND next_sync_at <= :now ORDER BY next_sync_at, id LIMIT 5` |
| `snapshots_one_active` (único) | fixar o snapshot ativo de uma fonte; comparações pendentes: `WHERE status = 'active' AND comparison_status IN ('pending', 'running')` (≤ 100 entradas no índice) |
| `snapshots_one_building` (único) | exclusão mútua da montagem; recuperação na partida: `WHERE status = 'building'` |
| `snapshots_to_purge` | poda: `WHERE offers_purged_at IS NULL AND status IN ('superseded', 'failed') ORDER BY source_id, generation LIMIT 1` |
| `UNIQUE (source_id, generation)` | histórico paginado de snapshots (`ORDER BY generation DESC`); retenção dos 30 mais recentes |
| `offers UNIQUE (snapshot_id, ordinal)` | lotes da montagem, da comparação (`ordinal > :cursor ORDER BY ordinal LIMIT 1000`) e da poda (`ORDER BY ordinal LIMIT 5000`) |
| `offers UNIQUE (snapshot_id, offer_key, duplicate_ordinal)` | ofertas do snapshot ativo com uma chave, ao decidir (≤ 64 linhas) |
| `offers_title` | lista de ofertas por título, com prefixo opcional `title_normalized >= :p AND title_normalized < :p_next` |
| `matches_verdict` | lista por veredito: `WHERE snapshot_id = :s AND verdict = 'missing' ORDER BY sort_key, offer_id` (veredito literal escolhido de enum fechado) |
| `matches_plan` | plano em dry-run ([seção 9](#9-plano-de-aquisição-em-dry-run)) |
| `matches_review` | fila de revisão: `WHERE snapshot_id = :s AND in_review = 1 ORDER BY sort_key, offer_id` |
| `decisions PK` | decisões de um lote de chaves ao comparar; upsert ao decidir |
| `decisions_recent` | lista de decisões de uma fonte, mais recentes primeiro |

Toda consulta exige `sourceId`. Não há visão global entre fontes no P0.

**Leituras do upstream** (só leitura, em lote, fatiadas abaixo de 32 766 binds no SQLite e de 65 535 no PostgreSQL):
- forma de busca → `title_search_terms (facet, match_term)`, pelo índice `idx_title_search_terms_facet_match_term` (baseline `:3375`), até 6 títulos por forma;
- IMDb em `tvg-id` → `title_external_ids`, pelo índice `idx_title_external_ids_source_value_nocase` (`:3458`);
- episódios → `episodes`, pelo índice `idx_episodes_title (title_id, season_number)` (`:2792`). `season_number` e `episode_number` são `TEXT` no upstream e são comparados na forma decimal canônica **[I]**;
- posse → `media_files (title_id, …)`, pelo índice `idx_media_files_title_path` (`:2808`), e `file_episode_map (episode_id)`, pelo índice `idx_file_episode_map_episode` (`:2796`). Também lê `video_height`.

## 7. Leitura consistente

Uma resposta nunca mistura snapshots. Toda leitura paginada segue três passos:

1. **Fixar:** `SELECT id, comparison_status, comparison_run, comparison_completed_at FROM ps_catalog_source_snapshots WHERE source_id = :source_id AND status = 'active'`. Sem linha → lista vazia com `snapshotId = null`.
2. **Ler a página** presa a esse snapshot, conferindo na mesma instrução que ele continua ativo:

```sql
SELECT m.offer_id, m.verdict, m.confidence, m.target_title_id, m.target_episode_id, m.target_name,
       o.title_raw, o.year, o.season_number, o.episode_number, o.resolution, o.video_codec, o.audio_hints_json
  FROM ps_catalog_source_snapshots s
  JOIN ps_catalog_matches m ON m.snapshot_id = s.id
  JOIN ps_catalog_offers o ON o.id = m.offer_id
 WHERE s.id = :snapshot_id AND s.status = 'active'
   AND m.snapshot_id = :snapshot_id AND m.in_plan = 1
   AND (m.sort_key, m.offer_id) > (:after_key, :after_id)   -- omitted on the first page
 ORDER BY m.sort_key, m.offer_id
 LIMIT :limit;
```

3. **Página vazia:** repetir o passo 1. Se o snapshot ativo ainda é o mesmo, a lista acabou de fato: o estado só anda em um sentido (`building → active → superseded`), então um snapshot ativo antes e depois da página estava ativo durante ela. Se mudou, a resposta é `CATALOG_SOURCE_PAGE_CURSOR_STALE`, e na primeira página a leitura recomeça uma vez.

O cursor é opaco e leva `(snapshot_id, sort_key, offer_id)`. Cursor de outro snapshot → `CATALOG_SOURCE_PAGE_CURSOR_STALE`. Toda resposta paginada devolve `snapshotId`, `comparisonStatus` e `comparisonCompletedAt`. Campos aninhados (oferta de uma comparação, contagens) são lidos com o mesmo `snapshot_id`. As contagens vêm das colunas do snapshot, gravadas uma vez ao concluir a comparação. Limites de página: ofertas e comparações têm padrão 100 e máximo 200; snapshots, 20 e 100; decisões, 50 e 100. Enquanto `comparison_status` não é `complete`, as linhas podem misturar a rodada anterior e a atual da comparação do **mesmo** snapshot, e a resposta avisa.

## 8. Transações

**Recuperar (na partida, antes do agendador).** Roda junto da reconciliação do upstream (`crates/scryer/src/main.rs:2155-2172`).
1. `UPDATE ps_catalog_source_snapshots SET status = 'failed', failure_reason = 'CATALOG_SOURCE_SYNC_INTERRUPTED', completed_at = :now WHERE status = 'building'`.
2. `UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending', comparison_run = comparison_run + 1 WHERE status = 'active' AND comparison_status = 'running'`. O cursor fica: a comparação retoma do ponto, e o upsert é idempotente. Um backup restaurado passa por essa mesma partida.

**Sincronizar** (ponto de entrada único `CatalogSourceSyncService::run(source_id, trigger, input)`, usado pelo job, pelo botão e pelo upload).
1. Tentar a trava em processo da fonte, sem esperar. Ocupada → `CATALOG_SOURCE_SYNC_IN_PROGRESS`.
2. **Reivindicar** (transação curta): trava da fonte. Arquivada → `CATALOG_SOURCE_ARCHIVED`. Desabilitada, com gatilho `schedule` → sai sem escrever. Depois, `last_generation = last_generation + 1` e `INSERT` do snapshot com `status = 'building'` e a `url_revision` lida. Violação de `one_building` → `CATALOG_SOURCE_SYNC_IN_PROGRESS`.
3. **Ler e gravar em lotes.** A leitura é em streaming e com limites ([seção 13](#13-limites)). A cada 1 000 entradas aceitas, uma transação: trava da fonte; `SELECT status … WHERE id = :b` precisa devolver `building`, senão a sincronização para; depois, `INSERT` das ofertas em lote. `duplicate_ordinal` vem de um contador em memória por `offer_key`.
4. **Fim da leitura.** Calcular `content_fingerprint` sobre os pares `(offer_key, duplicate_ordinal)` em ordem binária. Se o conjunto de valores sensíveis cresceu depois do primeiro lote, verificar as ofertas já gravadas no `building`, em lotes, antes de ativar ([seção 10](#10-segredos-e-rede)). Recusas finais: `CATALOG_SOURCE_EMPTY`, `CATALOG_SOURCE_TRUNCATED` e `CATALOG_SOURCE_MASS_WITHDRAWAL`. A última vale quando a contagem cai abaixo de 50% da do snapshot ativo e não veio `allowMassWithdrawal`.
5. **Ativar** (transação curta, custo fixo): trava da fonte; a fonte não pode estar arquivada e `url_revision` tem de ser igual à do snapshot (senão `CATALOG_SOURCE_SYNC_SUPERSEDED`). Depois:
   - `UPDATE … SET status = 'superseded', superseded_at = :now WHERE source_id = :s AND status = 'active'`;
   - `UPDATE … SET status = 'active', activated_at = :now, completed_at = :now, comparison_status = 'pending', comparison_run = comparison_run + 1, comparison_cursor = NULL WHERE id = :b AND status = 'building'`, que tem de afetar 1 linha, senão rollback;
   - `UPDATE ps_catalog_sources SET last_sync_*, next_sync_at = :now + intervalo`.
   O evento `CatalogSourceSnapshotActivated` vem depois do commit.
6. **Falhar** (qualquer passo depois de 2): trava da fonte. `UPDATE … SET status = 'failed', failure_reason = :code WHERE id = :b AND status = 'building'`, e grava `last_sync_*` e `next_sync_at` com espera (`min(intervalo, 2^n × 15 min)`). O código é o da recusa, nunca o texto do erro. Gera o evento `CatalogSourceSyncFailed`. Recusa antes do passo 2 grava só `last_sync_*`, sem snapshot.

A sincronização sempre ativa um snapshot novo, mesmo com conteúdo igual. É simples e correto. O custo é regravar as ofertas e recomparar a cada intervalo. A tela mostra "conteúdo igual ao anterior" quando o `content_fingerprint` repete.

**Podar** (fase do job, em lotes limitados, linhas próprias do fork):
1. Escolher pelo `snapshots_to_purge` um snapshot `superseded` ou `failed` com ofertas.
2. Em transação, com a trava da fonte: `DELETE FROM ps_catalog_offers WHERE id IN (SELECT id FROM ps_catalog_offers WHERE snapshot_id = :s ORDER BY ordinal LIMIT 5000)`. As comparações vão junto por `CASCADE`, no máximo 5 000. O estado do snapshot não volta, então repetir é seguro.
3. Lote vazio → `offers_purged_at = :now`.
4. Por fonte, apagar os snapshots além dos 30 mais recentes que já estejam `superseded` ou `failed` com `offers_purged_at` preenchido: `WHERE source_id = :s AND generation < :gen_do_30º`, até 100 por vez.

O snapshot ativo e o `building` nunca são podados. A poda não toca decisões.

**Comparar** (fase do job, para cada snapshot com `comparison_status IN ('pending', 'running')`):
1. Transação: trava da fonte; o snapshot tem de estar `active`; `comparison_status = 'running'`; ler `comparison_run` e `comparison_cursor`.
2. Fora de transação: ler 1 000 ofertas com `ordinal > :cursor`, as decisões das chaves do lote e os fatos do catálogo local em lote ([seção 6](#6-índices-e-a-consulta-que-cada-um-serve)), inclusive os alvos das decisões `accept`. Depois, calcular os vereditos pela função pura.
3. Transação: trava da fonte; `UPDATE … SET comparison_cursor = :novo WHERE id = :s AND status = 'active' AND comparison_run = :lido` tem de afetar 1 linha, senão rollback e o lote é descartado. Reler as decisões das chaves do lote: se alguma difere da lida no passo 2, rollback, e o lote recomeça. Depois, upsert das comparações (`INSERT … ON CONFLICT (offer_id) DO UPDATE`).
4. Sem ofertas restantes: numa transação com o mesmo CAS, contagens por veredito via `GROUP BY` sobre `matches_verdict`, `comparison_status = 'complete'`, `comparison_completed_at` e `comparison_policy_version`. Evento `CatalogSourceComparisonCompleted`.
5. Erro na leitura do catálogo local → `comparison_status = 'failed'` com `comparison_failure_reason`. Uma nova ativação ou o pedido de recalcular retoma.

**Recalcular a pedido:** trava da fonte; `comparison_status = 'pending'`, `comparison_run = comparison_run + 1`, `comparison_cursor = NULL` no snapshot ativo. Um lote em voo falha no CAS do passo 3. Mudança no catálogo local não dispara nada: a tela mostra a idade da comparação e o botão.

**Decidir** (`decideCatalogOffer(sourceId, offerKey, decision, targetTitleId?, targetEpisodeId?)`):
1. Fora de transação: validar o alvo (o título existe e o episódio pertence a ele; senão `CATALOG_SOURCE_DECISION_TARGET_INVALID`) e ler a posse dele.
2. Transação: trava da fonte; `INSERT … ON CONFLICT (source_id, offer_key) DO UPDATE` substitui a decisão anterior na mesma instrução.
3. Na mesma transação: atualizar as comparações das ofertas do snapshot ativo com essa chave (≤ 64 linhas), com o veredito calculado da decisão e da posse do passo 1.
4. **Desfazer** (`clearCatalogOfferDecision`): calcular antes, fora de transação, o veredito heurístico dessas ofertas. Depois, na transação com a trava da fonte, apagar a linha da decisão e atualizar as mesmas comparações. São linhas do fork, não dado do usuário.

Como o passo 3 de comparar relê as decisões sob a trava da fonte, um lote em voo nunca sobrescreve uma decisão mais nova.

**Arquivar** (`archiveCatalogSource`), transação curta: trava da fonte; `archived_at`, `archived_by_user_id`, `enabled = 0`, `next_sync_at = NULL`; `building` da fonte → `failed` (`CATALOG_SOURCE_ARCHIVED`); `active` da fonte → `superseded`. A fonte sai na hora da sincronização, da comparação e do plano, porque todo leitor exige o snapshot `active`. As decisões ficam. As ofertas são podadas depois. **Desarquivar** limpa `archived_at`, liga `enabled` e agenda `next_sync_at = :now`. A fonte arquivada conta no teto de 100.

### 8.1 Precedência da decisão

Para cada oferta, a decisão de `(source_id, offer_key)` vem antes de qualquer heurística:
- `accept` → o alvo é o da decisão, com confiança 100. O veredito sai da posse do alvo (`owned`, `missing` ou `version_differs`). Se o alvo sumiu do catálogo, o veredito é `uncertain` com `CATALOG_SOURCE_COMPARE_TARGET_REMOVED`, e a decisão fica.
- `reject` → `not_in_catalog`, fora do plano e da revisão.
- `ignore` → o veredito é calculado pela heurística, mas a oferta fica fora do plano e da revisão.

`in_review = 1` só para `uncertain` sem decisão. `in_plan = 1` só para `missing` ou `version_differs`, sem decisão `reject` ou `ignore` e com a faceta do alvo habilitada. `disabled_facets()` é lido uma vez por passagem ([regra do `AGENTS.md` do repositório](../../AGENTS.md)).

## 9. Plano de aquisição em dry-run

`catalogAcquisitionPlan(sourceId, first, after)` é a leitura da [seção 7](#7-leitura-consistente) sobre `matches_plan`, paginada em SQL e **não persistida**. Cada item traz a oferta (só campos textuais), o alvo local, o veredito e o motivo. A resposta leva `snapshotId`, `comparisonCompletedAt` e `warning: COMPARISON_INCOMPLETE` quando `comparison_status` não é `complete`.

Várias ofertas para o mesmo alvo aparecem juntas, na ordem do título. Escolher uma por alvo está adiado. Nenhuma rota do P0 executa download: o P0 não tem mutation de execução.

## 10. Segredos e rede

- **URL da fonte:** cifrada com `encrypt_value(…, require_key = true)` (`crates/scryer-infrastructure-crypto/src/config.rs:42`). Sem chave → `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`. A resposta GraphQL expõe só `url: SecretValue { stored }` e o nome dado pelo operador. Nenhum host é exibido.
- **URL de oferta:** só vive em memória, num tipo com `Debug` e `Display` redigidos. **Não é persistida, nem hasheada, nem decomposta**: nada de host, extensão, ID de caminho, logo (`tvg-logo`) ou forma. A chave e os fingerprints usam só campos textuais da linha `#EXTINF`.
- **Valores sensíveis conhecidos:** userinfo, valores de query e segmentos de caminho da URL da fonte, mais os mesmos componentes da URL de cada entrada. Cada valor entra cru e decodificado de percent-encoding. Metadado com um desses valores (4 caracteres ou mais, sem diferenciar maiúsculas) rejeita a entrada com `CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`. `tvg-id` com valor sensível vira ausente. Os valores da URL da fonte são conhecidos antes do primeiro lote. Se surgir um valor novo depois do primeiro lote, o passo 4 de sincronizar reverifica as linhas já gravadas antes de ativar. O `building` nunca é lido por GraphQL.
- **Risco residual declarado:** segredo com menos de 4 caracteres, ou em forma não coberta (base64), pode passar num metadado.
- **Erros de terceiros:** classificados uma vez, na fronteira, em código e fatos tipados (`OutboundDestinationError`, `crates/scryer-outbound-http/src/lib.rs:1219`; `reqwest::Error::is_*`; status HTTP). O texto e a cadeia de causas nunca são formatados para log, erro, evento ou banco.
- **Rede:** só destino público (`prepare_untrusted_public_http_target`, `crates/scryer-outbound-http/src/lib.rs:1316`). Redirect revalidado a cada salto, até 3 (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`). Sem cabeçalho de credencial nem cookie. Sem `If-None-Match` nem `If-Modified-Since`, e nada da resposta HTTP é guardado.

## 11. Chave de oferta (identidade fraca)

`offer_key = blake3_identity_hex(HashDomain::CatalogSourceOfferKey, tupla)` (`crates/scryer-application/src/helpers.rs:471`). Cada campo da tupla vira `<bytes>:<valor>`, e campo ausente vira `~`, na ordem: `key_version` (1), `kind`, `title_normalized`, `year`, `season_number`, `episode_number`, `tvg_id` canônico (aparado, minúsculo, `[a-z0-9._-]{1,128}`, senão ausente). `title_normalized` é `title_lookup_form` do título limpo (`crates/scryer-domain/src/title_spelling.rs:380`).

- Resolução, codec, áudio, grupo, `tvg-name` e título bruto **não** entram na chave. Entradas que diferem só neles têm a mesma chave e são duplicatas, distinguidas por `duplicate_ordinal` (1, 2, … na ordem do arquivo; acima de 64 → `CATALOG_SOURCE_ENTRY_DUPLICATE_LIMIT`).
- **A identidade é fraca.** A chave diz "uma entrada com este título normalizado, ano, temporada, episódio e `tvg-id`", não "o mesmo item do provedor". Dois filmes homônimos sem ano e sem `tvg-id` têm a mesma chave. O mesmo item retitulado pelo provedor ganha outra chave. Uma decisão vale para toda entrada com a mesma chave, em qualquer snapshot, e só isso. A tela mostra o título da entrada ao lado do título gravado na decisão (`offer_title`) para o operador ver a divergência.
- Nada se herda pela ordem: a decisão não usa `duplicate_ordinal`, e a comparação é recalculada por inteiro a cada snapshot.
- Entrada de canal ao vivo, HLS ou DASH é rejeitada. Título com intervalo de episódios entra como `unknown`.

## 12. Comparação

Função pura `compare(offer, local_facts, decision, policy) -> MatchVerdict`, no modelo de `evaluate` de Lists (`crates/scryer-application/src/lists/evaluate.rs:64`). Política `catalog-compare-v1`.

| Veredito | Quando |
| --- | --- |
| `owned` | alvo único e o catálogo local tem **agora** arquivo vinculado ao alvo, sem resolução maior na oferta |
| `version_differs` | como `owned`, mas a resolução da oferta é maior que a maior entre os arquivos vinculados (`video_height`); faltando resolução de um dos lados, o veredito é `owned` |
| `missing` | alvo único e o catálogo local não tem agora arquivo vinculado (filme: nenhuma linha em `media_files` com o `title_id`; episódio: nenhuma em `file_episode_map` com o `episode_id`) |
| `not_in_catalog` | nenhum título local com a forma de busca nem com o IMDb do `tvg-id`, ou decisão `reject` |
| `uncertain` | qualquer outro caso: vários candidatos, confiança abaixo do limiar, episódio que não existe no catálogo local, `kind = 'unknown'`, alvo removido |

**`missing` significa só "o catálogo local não tem arquivo vinculado agora".** Não é inferido de varredura, de root nem de disco. Se o fato não pode ser afirmado, o veredito é `uncertain`.

**Confiança** (inteiro de 0 a 100, sem aritmética de ponto flutuante):

| Evidência | Filme | Episódio |
| --- | --- | --- |
| IMDb do `tvg-id` igual | 100 | — |
| forma de busca igual e ano igual | 95 | — |
| forma de busca igual, ano ausente de um lado | 85 | — |
| forma de busca igual, ano ±1 | 80 | — |
| uma única série (faceta série ou anime) com a forma, e o episódio `(temporada, episódio)` existe | — | 95 |

Conflito duro descarta o candidato: diferença de ano de 2 ou mais, tipo incompatível com a faceta, ou IMDb divergente. Alvo automático exige confiança de 95 ou mais e folga de 5 ou mais sobre o segundo candidato. Com 6 títulos numa forma de busca, o veredito é `uncertain` (`CATALOG_SOURCE_COMPARE_TOO_MANY_CANDIDATES`). `candidates_json` guarda até 5 candidatos `{title_id, episode_id, name (≤ 200), year, confidence}`, ordenados por confiança e depois por `title_id`.

**Custo:** por lote de 1 000 ofertas, 4 a 5 leituras em lote ao upstream e 1 transação de escrita. Não há consulta por oferta.

## 13. Limites

- **Fontes:** 100 por instância, contando as arquivadas (`CATALOG_SOURCE_LIMIT_REACHED`).
- **Entradas:** 500 000 por snapshot (`CATALOG_SOURCE_TOO_MANY_ENTRIES`). Linha de até 64 KiB (`_LINE_TOO_LONG`).
- **Tamanho:** URL com até 512 MiB lidos em pedaços, contados na leitura (`_BODY_TOO_LARGE`). Upload pelo escalar `Upload`, sob o teto de 64 MiB de `/graphql` (`crates/scryer/src/middleware.rs:57`). Para upload, o teto efetivo é 64 MiB, e a recusa do middleware chega antes do PrimeScryer.
- **Memória:** contador de duplicatas e pares do fingerprint, cerca de 40 MB no teto **[I]**, medido na `PSC-30`.
- **Lotes:** 1 000 na montagem e na comparação, 5 000 na poda, 100 snapshots por passagem de retenção.
- **Job:** `JobKey::CatalogSourceSync`, intervalo de 15 min, como `ListSync` (`crates/scryer-application/src/jobs/definitions.rs:469`, `:497`). Ordem: sincronizar até 5 fontes vencidas → comparar até 50 000 ofertas → podar até 50 000 ofertas. Um tick sem trabalho não escreve: as três fases começam por leituras indexadas.

## 14. Invariantes

1. No máximo um `active` e um `building` por fonte (índices únicos parciais).
2. Estados só andam assim: `building → active → superseded` e `building → failed`. Nada volta.
3. Todo leitor de ofertas e comparações filtra o snapshot `active` na própria instrução. Ofertas de snapshot terminal só existem até a poda.
4. A comparação de uma oferta pertence ao mesmo snapshot da oferta (FK composta `(offer_id, snapshot_id)`).
5. `in_plan` e `in_review` nunca valem 1 juntos.
6. Uma decisão por `(source_id, offer_key)`. A decisão nunca é apagada pela poda, por snapshot ou por arquivamento.
7. Fonte arquivada: `enabled = 0`, `next_sync_at` nulo, sem `active` nem `building`.
8. Camada de escrita (sem `CHECK`, por serem enumerações abertas): `origin = 'url'` exige `url_encrypted`; `decision = 'accept'` exige `target_title_id`; `reject` e `ignore` exigem alvo nulo; inteiros ligados sempre como `i64`. Testes de store provam cada uma nos dois motores (`PSC-25`).
9. Nenhuma coluna guarda URL de oferta ou derivado dela. Nenhum texto de erro de terceiro é guardado.

**Códigos** (módulo `catalog_sources/refusal.rs`, no formato de `crates/scryer-application/src/lists/refusal.rs`, via `AppError::validation_refused`):
- **Fonte:** `CATALOG_SOURCE_NAME_REQUIRED`, `_NAME_TAKEN`, `_LIMIT_REACHED`, `_URL_REQUIRED`, `_URL_INVALID`, `_URL_SCHEME_UNSUPPORTED`, `_URL_EMBEDDED_CREDENTIALS`, `_INTERVAL_INVALID`, `_ARCHIVED`, `_ENCRYPTION_KEY_UNAVAILABLE`.
- **Rede e leitura:** `_DESTINATION_PRIVATE`, `_DESTINATION_BLOCKED`, `_DESTINATION_UNRESOLVED`, `_REDIRECT_INVALID`, `_REDIRECT_LIMIT_EXCEEDED`, `_FETCH_FAILED` (status como fato), `_FETCH_TIMEOUT`, `_BODY_TOO_LARGE`.
- **Conteúdo:** `_NOT_M3U`, `_HLS_MANIFEST`, `_LINE_TOO_LONG`, `_TOO_MANY_ENTRIES`, `_TRUNCATED`, `_EMPTY`, `_MASS_WITHDRAWAL`.
- **Sincronização, consulta e decisão:** `_SYNC_IN_PROGRESS`, `_SYNC_SUPERSEDED`, `_SYNC_INTERRUPTED`, `_PAGE_CURSOR_INVALID`, `_PAGE_CURSOR_STALE`, `_DECISION_TARGET_INVALID`.
- **Motivos gravados nas contagens de `rejections_json`:** `CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`, `_TITLE_MISSING`, `_FIELD_TOO_LONG`, `_DIRECTIVE_MALFORMED`, `_SECRET_IN_METADATA`, `_DUPLICATE_LIMIT`.
- **Motivos de comparação** (`reason_code`): `CATALOG_SOURCE_COMPARE_AMBIGUOUS`, `_LOW_CONFIDENCE`, `_TOO_MANY_CANDIDATES`, `_EPISODE_UNKNOWN`, `_KIND_UNKNOWN`, `_TARGET_REMOVED`, `_FACET_DISABLED`.

**Eventos:** `CatalogSourceChanged`, `CatalogSourceSnapshotActivated`, `CatalogSourceSyncFailed`, `CatalogSourceComparisonCompleted` e `CatalogSourceDecisionChanged`. O payload leva só IDs, geração, contagens e códigos.

**GraphQL e permissões:** todas as queries pedem `require_app_permission(ManageCatalogSettings)` (`crates/scryer-interface-core/src/lib.rs:1334`); `sync`, `upload`, `decide`, `clearDecision` e `recompute` também. `create`, `update`, `archive` e `unarchive` de fonte pedem `require_config_app_permission`, com step-up (`:1346`).

## 15. Adiado

Uma linha por item. Nenhum tem desenho no P0.

- Lease, token de posse e takeover entre processos.
- Histórico de presença de ofertas (vigência, retirada, volta, reidentificação).
- Variantes como tabela própria.
- Fila incremental de comparação e reação a eventos do catálogo local.
- Planos salvos, revalidação e expiração de plano.
- Escolha automática de uma oferta por alvo no plano.
- Exclusão e expurgo de fonte.
- ETag, Last-Modified e 304.
- Pular a ativação quando o conteúdo é igual ao do snapshot ativo.
- Identidade por URL, por ID do provedor ou por Xtream.
- Resumo global entre fontes e filtros extras (tipo, faceta, biblioteca, motivo).
- Comparação por idioma, áudio e codec, além da resolução.
- Heurística de anime por número absoluto e intervalos de episódio.
- Grafia relaxada no casamento.
- Histórico de decisões.
- Qualquer coisa com IA.

## 16. Histórico de revisão

**Decisões do dono** (todas pendentes de aprovação):
- **D1 — Retenção.** Só o snapshot ativo tem ofertas e comparações. Guardam-se os resumos dos últimos 30 snapshots por fonte, e as decisões ficam para sempre.
- **D2 — Decisões.** Uma por `(fonte, offer_key)`, substituída por upsert, sem histórico no P0. Arquivar a fonte as preserva, e não há exclusão.
- **D3** deixou de existir: não há exclusão de fonte no P0.
- **D4 — Identidade.** A chave é um hash dos campos textuais da entrada (`key_version` 1) e é fraca, como declarado. Uma decisão vale para toda entrada com a mesma chave. Mudar a fórmula exige `key_version` nova.

**Bloqueantes da segunda revisão:**
- **A** (posse, lease, renovação vencida, serialização com a exclusão): deixa de existir porque não há lease nem exclusão. A exclusão mútua vem da trava em processo, do índice `one_building` e da recuperação na partida, sob a trava da fonte em ordem única ([seções 2](#2-premissa-de-instância-única) e [8](#8-transações)).
- **B** (estágio, leitores e revisão discordam sobre a linha publicada): deixa de existir porque cada oferta pertence a um snapshot e o leitor fixa o snapshot ativo e o confere na mesma instrução ([seção 7](#7-leitura-consistente)). Não há linha em estágio visível nem vigência.
- **C** (reidentificação em streaming depende da ordem; conflito contornável): deixa de existir porque não há reidentificação entre gerações nem herança por ordem. A chave é por entrada, e a identidade fraca está declarada ([seção 11](#11-chave-de-oferta-identidade-fraca)).
- **D** (fila perde invalidações; plano com fatos velhos): deixa de existir porque não há fila nem plano persistido. A comparação é refeita por inteiro, com CAS em `comparison_run` e releitura das decisões sob a trava. O plano é lido na hora, com a idade da comparação e um aviso.
- **E** (varredura de faceta não prova ausência): resolvido por definição: `missing` é só "sem arquivo vinculado agora no catálogo local", sem inferência de varredura. Quando não dá para afirmar, o veredito é `uncertain`.
- **F** (campos da URL vazam segredo; ETag em claro; cadeia de erro): resolvido por não persistir nada da URL de oferta, por tirar ETag e Last-Modified, e por nunca formatar erro de transporte. A reverificação antes de ativar cobre o segredo aprendido tarde ([seção 10](#10-segredos-e-rede)).
- **G** (poda e expurgo sem vigência nem retomada limitada): deixa de existir porque não há expurgo nem vigência. A poda apaga em lotes de 5 000 ofertas de snapshots terminais, cujo estado não volta. A comparação vai junto, e decisões e resumos ficam.
- **H** (segunda resolução bate no índice; reabrir não invalida o vínculo): deixa de existir porque não há itens de revisão com estados. A decisão é uma linha por chave, substituída por upsert, e a comparação das ofertas afetadas é refeita na mesma transação ([seção 8](#8-transações)).

Os achados importantes I a O caem junto com os cortes: finalização, paridade do DDL (tipos, bytes e booleanos agora iguais), índices por consulta, recuperação limitada por chave, restore pela recuperação na partida, plano não persistido e terminais com contrato único. A versão 2 e o histórico da primeira revisão estão no histórico do Git (`417e2fdcf`).
