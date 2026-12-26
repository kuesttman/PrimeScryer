# PrimeScryer — Modelo de domínio do P0

- **Versão 3.12**, 2026-12-26. A 3.12 alinha o documento ao código entregue depois de 19/12 ([seção 16](#16-histórico-de-revisão)). Antes dela, a emenda 3.11 das [seções 7](#7-leitura-consistente), [8](#8-transações), [9](#9-plano-de-aquisição-em-dry-run), [10](#10-segredos-e-rede), [13](#13-limites) e [14](#14-invariantes) (API GraphQL de comparação: estado com motivo de falha e contagens só com `complete`, itens com o tipo da oferta e a decisão aplicada, cursores opacos, decidir, desfazer e recalcular sem step-up, fila e lista por veredito sem filtro de faceta; exceção estreita da classificação do tipo da oferta à [seção 10](#10-segredos-e-rede)(a), valores técnicos só do texto que o saneamento mantém; e correções de redação do orçamento da comparação e do anti-join da fila), resolvida na `PSC-28b`, sobre a versão 3.10 (emenda 3.10 das [seções 10](#10-segredos-e-rede), [13](#13-limites) e [14](#14-invariantes) (API GraphQL: a fonte diz só se há URL guardada, a sincronização responde ao reivindicar o snapshot, códigos na fronteira do serviço de fontes, `CATALOG_SOURCE_UPLOAD_INVALID`, `CATALOG_SOURCE_UPLOAD_ORIGIN_URL` e o teto do upload no serviço), resolvida na `PSC-28a`), sobre a versão 3.9 (emenda 3.9 das [seções 8](#8-transações), [13](#13-limites) e [14](#14-invariantes) (fase de comparar: rodízio que retoma na fonte não atendida, orçamento por ofertas lidas, fim da rodada no múltiplo exato do orçamento, falhas e códigos), resolvida na `PSC-25b3b`), sobre a versão 3.8 (emenda 3.8 da [seção 8](#8-transações) (`building` órfão falhado pela reivindicação; desarquivar por origem) e da [seção 10](#10-segredos-e-rede) (guarda de destino público e cliente direto na rede; log do transporte fora da garantia), resolvidas na `PSC-25b3a`), sobre a versão 3.7 (emenda 3.7 da [seção 7](#7-leitura-consistente) (página parcial em qualquer status, `OFFSET 0` do anti-join da fila no PostgreSQL e custo das decisões ainda não cobertas por rodada, resolvidos na `PSC-25b2b`)), sobre a versão 3.6 (emenda 3.6 das [seções 6](#6-índices-e-a-consulta-que-cada-um-serve) e [12](#12-comparação): desvios do coletor de fatos locais aprovados na `PSC-25b2a`), sobre a versão 3.5 (emenda 3.5 da [seção 8](#8-transações), com agenda, backoff e poda resolvidos na `PSC-25b1`), sobre a versão 3.4 (emenda provisória da comparação ([seções 6](#6-índices-e-a-consulta-que-cada-um-serve), [8.1](#81-precedência-da-decisão), [12](#12-comparação) e [14](#14-invariantes)), pendente de confirmação do dono na D6), sobre a versão 3.3 (emenda provisória da regra de componentes sensíveis da [seção 10](#10-segredos-e-rede)(b), pendente na D5), sobre a versão 3.2 (ajustes finais da rechecagem da 3.1, commits `93c3b6f1a`..`a0f7c938c`), dentro do corte de 5 tabelas da versão 3 (commit `c36448e3c`). A [seção 16](#16-histórico-de-revisão) responde a cada achado.
- **Base:** commit `dcfbc6c72` (Scryer 0.23.3). **Tarefa:** `PSC-16`. As migrations `0001` a `0006` da trilha `ps` existem (`crates/scryer/src/db/primescryer/`).
- **Evidência:** todo `caminho:linha` foi conferido no commit base e pode ter mudado de linha; o que a 3.12 acrescenta foi conferido no commit `88682b3df`. **[I]** marca inferência a confirmar na tarefa indicada.

## 1. Visão

Fonte M3U (URL pública ou upload) → snapshot → ofertas do snapshot ativo → comparação com o catálogo local → decisão do operador → plano de aquisição em dry-run. **O P0 terminou no dry-run.** Depois dele entrou o download explícito de ofertas, pedido pelo operador ([seção 9.1](#91-download-de-ofertas)); o plano em si não baixa nada, e esta área não apaga arquivo do usuário. As linhas que ela apaga são as próprias, em tabelas `ps_*`.

Regras fixas:
1. Crescer por adição: nenhuma coluna ou linha de esquema do upstream muda (a exceção são índices `ps_idx_*` de manutenção, criados na partida por `maintenance_indexes.rs`); tabelas novas têm prefixo `ps_` e trilha própria de migrations ([ADR 0001](adr/0001-crescer-por-adicao-e-trilha-ps.md)).
2. Sem FK para tabela do upstream e sem ciclo de FK entre tabelas `ps_*` (a única autorreferência é `ps_identify_budgets.parent_budget_id`, adiada até o commit). O `CHECK` só impede uma linha de ser o próprio pai. O ordenador do backup ignora a autorreferência e recusa ciclo entre tabelas (`crates/scryer-infrastructure-runtime/src/sqlite_backup.rs`).
3. Nenhuma URL de oferta é persistida, nem algo derivado dela ([seção 10](#10-segredos-e-rede)).
4. Permissão `AppPermission::ManageCatalogSettings` (`crates/scryer-domain/src/lib.rs:448`). Área `catalog_sources`, job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*` e `CATALOG_COMPARISON_*`. O casamento usa só o catálogo local.

## 2. Premissa de instância única

O Scryer é instância única por banco, por desenho do upstream: "Scryer is intentionally single-instance" (`crates/scryer-application/src/services/guards.rs:324`), e as travas de runtime "não coordenam processos separados nem réplicas" (`crates/scryer-application/src/services/runtime.rs:47-50`). Na partida, o upstream reconcilia execuções interrompidas antes de ligar os pollers (`crates/scryer/src/main.rs:2155-2172`; pollers a partir de `:2453`).

**A premissa não é imposta.** Só o tray do macOS toma um `flock` (`crates/scryer/src/tray/macos.rs:193-214`). O P0 não acrescenta trava entre processos, porque o modelo não publica nada errado se dois processos dividirem o banco: o índice único `one_building` impede duas montagens na mesma fonte; todo lote e terminal da montagem confirma `status = 'building'` sob a trava da fonte; todo lote e terminal da comparação confirma `(comparison_status, comparison_run, comparison_cursor)` sob a mesma trava. Pior caso com dois processos: uma sincronização ou uma comparação perdida, nunca uma publicação errada.

**Trava da fonte** = início de toda transação que escreve nas tabelas da fonte. No PostgreSQL, `SELECT … FROM ps_catalog_sources WHERE id = :id FOR UPDATE`, como Lists (`crates/scryer-infrastructure-library/src/media/lists/subscriptions.rs:326-338`). No SQLite, `run_in_transaction` segura o writer gate local, abre `pool.begin()` e repete a closure inteira em `busy` (`crates/scryer-infrastructure-sql/src/runtime.rs:426-469`). Toda escrita da área passa por esse wrapper, e toda closure é reexecutável. Ordem única: fonte, depois snapshot, depois linhas filhas.

## 3. Tabelas

| Tabela | O que guarda | Cardinalidade | Retenção | Backup |
| --- | --- | --- | --- | --- |
| `ps_catalog_sources` | Configuração, URL cifrada, agenda, último resultado, arquivamento | ≤ 100, contando as arquivadas | para sempre (sem exclusão no P0) | Export |
| `ps_catalog_source_snapshots` | Uma sincronização: estado, contagens, estado da comparação, resumo do veredito | ≤ 30 por fonte após a poda, mais o `building` | resumos dos 30 mais recentes por fonte | Export |
| `ps_catalog_offers` | Entradas aceitas de **um** snapshot, só campos textuais | ≤ 500 000 por snapshot | só o snapshot ativo após a poda | Export |
| `ps_catalog_matches` | Veredito por oferta do snapshot ativo, com até 5 candidatos | 1 por oferta | morre com a oferta (`CASCADE`, em lotes) | Export |
| `ps_catalog_review_decisions` | Decisão do operador por `(fonte, offer_key)` | 1 por chave | para sempre | Export |
| `ps_catalog_offer_downloads` | Pedido de download de uma oferta e seu alvo | 1 aberto por oferta e alvo; fechados acumulam | aberto nunca; fechado segue a retenção do histórico | Export |
| `ps_catalog_numbering_changes` | Episódios e pontes de numeração alterados, à espera de reabrir comparações | vazia em repouso | apagada ao assentar | Export |

O ledger `ps_schema_migrations` é `Ignore`. Na área de fontes não há tabela de estado de job, fila, candidatos, variantes nem plano. As tabelas `ps_identify_*` estão na [seção 3.1](#31-identificação-assistida). **Domínio comum (vale na fronteira de escrita e no restore das tabelas `ps_*`).** Todo texto é UTF-8 sem NUL e sem caractere de controle, definido como C0 (U+0000–U+001F), DEL (U+007F) e C1 (U+0080–U+009F); a validação recusa ou anula o campo antes do bind. Todo inteiro é ligado como `i64`. Datas são UTC: no SQLite, `TEXT` de largura fixa `YYYY-MM-DDTHH:MM:SS.sssZ` (`crates/scryer/src/db/baselines/0341_baseline.sql:2550`); no PostgreSQL, `timestamptz`, truncado em milissegundos. O restore regrava cada instante das tabelas `ps_*` nessa forma, venha o bundle de qualquer um dos motores, e recusa o valor que não for instante (`SECURITY_BACKUP_BUNDLE_FORK_TABLE_INSTANT_INVALID`). O DDL SQLite repete a proibição de NUL (`instr(col, char(0)) = 0`) nas colunas de texto vindas da lista ou do operador; o PostgreSQL já rejeita NUL em `text`. `resolution`, `video_codec` e os itens de `audio_hints_json` não carregam texto da lista: são valores canônicos que o parser gera a partir de listas fechadas (fora delas, o campo fica nulo ou o item sai), cada um em `[a-z0-9]`, de 1 a 16 caracteres. O DDL restringe `resolution` e `video_codec` a essa forma e `audio_hints_json` ao mesmo alfabeto mais aspas, vírgula e colchetes. No SQLite, o `instr` acompanha o `GLOB`, que para no primeiro NUL. **Os dois DDLs são equivalentes sobre o domínio validado**: a afinidade `INTEGER` do SQLite e os `CHECK` que só ele tem não mudam nada dentro desse domínio.

**Convenções.** IDs `TEXT` com UUID da aplicação, até 64 caracteres. Booleanos são `0/1` nos dois motores (`smallint` no PostgreSQL), então o SQL é o mesmo. Limites de texto contam caracteres; limites de JSON contam bytes (`length(CAST(x AS BLOB))` no SQLite, `octet_length` no PostgreSQL). Enumeração aberta não tem `CHECK`, porque mudar `CHECK` no SQLite reconstrói a tabela (`crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262`). Predicado de estado em SQL é sempre literal.

### 3.1 Identificação assistida

Migration `0002` (`PSC-90`). Hoje existem as tabelas, o dossiê `identify-dossier-v1` (até 49 152 bytes, `crates/scryer-application/src/identify/`) e o store (`media/identify_store.rs`): gravar dossiê e payload, ler e estender o payload (90 dias), podar payload e cache em lotes de 500 e paginar a fila de sugestões (até 100). O backup também as acessa (o restore apaga as reservas). **Planejado:** a integração no produto (chamada a modelo, controle de orçamento, job, API e quem chama a poda), ainda sem chamador do store. Os códigos `IDENTIFY_*` (`identify/refusal.rs`) descrevem esse fluxo.

| Tabela | O que guarda | Backup |
| --- | --- | --- |
| `ps_identify_budgets` | Teto, gasto e reserva em micro-USD | Export (reserva zerada no restore) |
| `ps_identify_budget_reservations` | Reserva por tentativa de modelo | Ignore |
| `ps_identify_runs` | Execução e contagens | Export |
| `ps_identify_dossiers` | Cabeçalho do dossiê e hashes | Export |
| `ps_identify_dossier_payloads` | Payload e envelope do servidor, com validade | ResetOnRestore |
| `ps_identify_suggestions` | Sugestão, verificação e decisão do operador | Export |
| `ps_identify_series_locks` | Trava temporária por `tmdb_id` | ResetOnRestore |
| `ps_identify_llm_cache` | Cache de resposta | ResetOnRestore |
| `ps_identify_working_blobs` | Manifesto de quadros extraídos | Ignore |
| `ps_identify_artifact_refs` | Uso de cada quadro por dossiê | ResetOnRestore |

## 4. DDL — SQLite (`crates/scryer/src/db/primescryer/sqlite/0001_catalog_sources.sql`)

```sql
CREATE TABLE ps_catalog_sources (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120 AND instr(name, char(0)) = 0),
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
    key_fingerprint TEXT,
    comparison_status TEXT NOT NULL DEFAULT 'pending',   -- 'pending' | 'running' | 'complete' | 'failed'
    comparison_run INTEGER NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor INTEGER NOT NULL DEFAULT 0 CHECK (comparison_cursor >= 0),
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
    title_raw TEXT NOT NULL CHECK (length(title_raw) BETWEEN 1 AND 512 AND instr(title_raw, char(0)) = 0),
    title_normalized TEXT NOT NULL CHECK (length(title_normalized) <= 512 AND instr(title_normalized, char(0)) = 0),
    year INTEGER CHECK (year BETWEEN 1870 AND 2200),
    season_number INTEGER CHECK (season_number BETWEEN 0 AND 9999), episode_number INTEGER CHECK (episode_number BETWEEN 0 AND 99999),
    group_title TEXT CHECK (length(group_title) <= 256 AND instr(group_title, char(0)) = 0),
    tvg_id TEXT CHECK (length(tvg_id) <= 128 AND instr(tvg_id, char(0)) = 0),
    tvg_name TEXT CHECK (length(tvg_name) <= 512 AND instr(tvg_name, char(0)) = 0),
    resolution TEXT CHECK (length(resolution) BETWEEN 1 AND 16 AND resolution NOT GLOB '*[^a-z0-9]*' AND instr(resolution, char(0)) = 0),           -- '480p'…'2160p'
    video_codec TEXT CHECK (length(video_codec) BETWEEN 1 AND 16 AND video_codec NOT GLOB '*[^a-z0-9]*' AND instr(video_codec, char(0)) = 0),    -- 'h264' | 'hevc' | 'av1' | …
    audio_hints_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(audio_hints_json AS BLOB)) <= 512 AND audio_hints_json NOT GLOB '*[^]a-z0-9",[]*' AND instr(audio_hints_json, char(0)) = 0),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL,
    comparison_run INTEGER NOT NULL CHECK (comparison_run >= 1),
    offer_key TEXT NOT NULL CHECK (length(offer_key) = 64),   -- copy of ps_catalog_offers.offer_key
    sort_key TEXT NOT NULL,                              -- copy of ps_catalog_offers.title_normalized
    verdict TEXT NOT NULL,                               -- 'owned' | 'missing' | 'version_differs' | 'not_in_catalog' | 'uncertain'
    reason_code TEXT,
    confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id TEXT, target_episode_id TEXT, target_facet TEXT,
    candidates_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(candidates_json AS BLOB)) <= 768),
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
    offer_title TEXT NOT NULL CHECK (length(offer_title) <= 512 AND instr(offer_title, char(0)) = 0),
    decided_by_user_id TEXT NOT NULL, decided_at TEXT NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
```

## 5. DDL — PostgreSQL (`crates/scryer/src/db/primescryer/postgres/0001_catalog_sources.sql`)

Mesmas tabelas, colunas, FKs e índices da seção 4, e os mesmos `CHECK` menos os de NUL. Só os tipos mudam: `timestamptz`, `bigint` e `smallint`, e `COLLATE "C"` nas colunas de texto usadas em ordenação ou cursor. O `COLLATE "C"` compara bytes como o SQLite.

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
    key_fingerprint text,
    comparison_status text NOT NULL DEFAULT 'pending',
    comparison_run bigint NOT NULL DEFAULT 0 CHECK (comparison_run >= 0), comparison_cursor bigint NOT NULL DEFAULT 0 CHECK (comparison_cursor >= 0),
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
    group_title text CHECK (length(group_title) <= 256),
    tvg_id text CHECK (length(tvg_id) <= 128),
    tvg_name text CHECK (length(tvg_name) <= 512),
    resolution text CHECK (resolution ~ '^[a-z0-9]{1,16}$'), video_codec text CHECK (video_codec ~ '^[a-z0-9]{1,16}$'),
    audio_hints_json text NOT NULL DEFAULT '[]' CHECK (octet_length(audio_hints_json) <= 512 AND audio_hints_json ~ '^[]["a-z0-9,]*$'),
    FOREIGN KEY (snapshot_id, source_id) REFERENCES ps_catalog_source_snapshots (id, source_id) ON DELETE CASCADE,
    UNIQUE (snapshot_id, ordinal),
    UNIQUE (snapshot_id, offer_key, duplicate_ordinal),
    UNIQUE (id, snapshot_id)
);
CREATE INDEX ps_idx_catalog_offers_title ON ps_catalog_offers (snapshot_id, title_normalized, id);

CREATE TABLE ps_catalog_matches (
    offer_id text COLLATE "C" PRIMARY KEY NOT NULL,
    snapshot_id text COLLATE "C" NOT NULL,
    comparison_run bigint NOT NULL CHECK (comparison_run >= 1),
    offer_key text COLLATE "C" NOT NULL CHECK (length(offer_key) = 64),
    sort_key text COLLATE "C" NOT NULL,
    verdict text COLLATE "C" NOT NULL,
    reason_code text,
    confidence smallint NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    target_title_id text, target_episode_id text, target_facet text,
    candidates_json text NOT NULL DEFAULT '[]' CHECK (octet_length(candidates_json) <= 768),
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
    offer_title text NOT NULL CHECK (length(offer_title) <= 512),
    decided_by_user_id text NOT NULL, decided_at timestamptz NOT NULL,
    PRIMARY KEY (source_id, offer_key),
    CHECK (target_episode_id IS NULL OR target_title_id IS NOT NULL)
);
CREATE INDEX ps_idx_catalog_decisions_recent ON ps_catalog_review_decisions (source_id, decided_at, offer_key);
```

### 5.1 Migrations seguintes

O DDL das seções 4 e 5 é o da `0001`. Depois vieram, nos dois motores:

| Migration | O que acrescenta |
| --- | --- |
| `0002_assisted_identification` | tabelas `ps_identify_*` ([seção 3.1](#31-identificação-assistida)) |
| `0003_catalog_offer_downloads` | em `ps_catalog_sources`, `acquisition_enabled` (0/1, padrão 0) e `acquisition_connections` (1 a 50, padrão 1); tabela `ps_catalog_offer_downloads` |
| `0004_catalog_decision_targets` | índice `ps_idx_catalog_decisions_target` (decisões `accept` de título, sem episódio) |
| `0005_catalog_numbering_changes` | tabela `ps_catalog_numbering_changes` |
| `0006_catalog_decision_episodes` | índices `ps_idx_catalog_decision_episodes` e `ps_idx_offer_downloads_open_title` |

- `ps_catalog_offer_downloads`: `download_id` (PK), `source_id` (FK para a fonte), `snapshot_id`, `offer_id`, `offer_key`, `offer_key_version`, `target_title_id`, `target_episode_ids` (JSON), `target_scope_key` (hash dos episódios), `output_stem` (até 160), `requested_at`, `closed_at`, `failure_reason` (só em linha fechada). Sem URL nem parte dela.
- `ps_catalog_numbering_changes`: `id`, `title_id`, `bridge_changed`, `created_episodes`. Sem FK.

Um binário recusa abrir um banco com migration aplicada acima da maior que ele conhece (`DATASTORE_MIGRATION_VERSION_TOO_NEW`): voltar a ele exige restaurar um backup com ledger compatível.

**Grafo de FKs:** snapshots → fontes, ofertas → snapshots, comparações → ofertas, decisões → fontes. Pedidos de download → fontes. Na área de fontes não há ciclo nem autorreferência, e nenhuma FK `ps_*` aponta para o upstream. O `CASCADE` a partir da fonte nunca dispara no P0, porque não há exclusão de fonte.

**Teto de `candidates_json`.** No máximo 5 objetos `{"title_id":"<id ≤ 64>","score":<0..100>,"reason":"<código ≤ 48, ASCII>"}`. Cada objeto ocupa até 13 + 64 + 10 + 3 + 11 + 48 + 2 = 151 bytes. Cinco objetos, 4 vírgulas e os colchetes somam 761 bytes. O `CHECK` usa 768. **Codec fixo:** JSON compacto, sem espaços; chaves sempre `title_id`, `score` e `reason`, nessa ordem; IDs e códigos só em `[A-Za-z0-9_-]`, sem escape; `score` inteiro de 0 a 100, sem sinal, fração nem expoente. A escrita gera esse formato, e o restore valida o mesmo formato e recusa a linha fora dele. Nenhum nome é guardado: a tela busca os nomes dos `title_id` da página numa instrução só.

## 6. Índices e a consulta que cada um serve

| Índice | Consulta |
| --- | --- |
| `sources_name` (único) | listar fontes por nome (≤ 100 linhas); unicidade do nome |
| `sources_due` | tick do job: `WHERE enabled = 1 AND next_sync_at IS NOT NULL AND next_sync_at <= :now ORDER BY next_sync_at, id LIMIT 5` |
| `snapshots_one_active` (único) | fixar o snapshot ativo de uma fonte; comparações pendentes: `WHERE status = 'active' AND comparison_status IN ('pending', 'running')` (≤ 100 entradas no índice) |
| `snapshots_one_building` (único) | exclusão mútua da montagem; recuperação na partida: `WHERE status = 'building'` |
| `snapshots_to_purge` | poda em rodízio: `WHERE source_id > :last AND offers_purged_at IS NULL AND status IN ('superseded', 'failed') ORDER BY source_id, generation LIMIT 1` |
| `UNIQUE (source_id, generation)` | histórico paginado (`ORDER BY generation DESC`); retenção dos 30 mais recentes; últimos 6 snapshots para o backoff |
| `offers UNIQUE (snapshot_id, ordinal)` | lotes da comparação (`ordinal > :cursor ORDER BY ordinal LIMIT 1000`) e da poda (`ORDER BY ordinal LIMIT 5000`) |
| `offers UNIQUE (snapshot_id, offer_key, duplicate_ordinal)` | existe oferta ativa com a chave, ao decidir |
| `offers_title` | lista de ofertas por título, com prefixo opcional `title_normalized >= :p AND title_normalized < :p_next` |
| `matches_verdict` | lista por veredito literal: `snapshot_id = :s AND verdict = 'missing' ORDER BY sort_key, offer_id` |
| `matches_plan` | plano em dry-run ([seção 9](#9-plano-de-aquisição-em-dry-run)) |
| `matches_review` | fila de revisão ([seção 7](#7-leitura-consistente)) |
| `decisions PK` | anti-join da fila; decisões de um lote de chaves; upsert ao decidir |
| `decisions_recent` | lista de decisões de uma fonte |
| `catalog_decisions_target`, `catalog_decision_episodes` | decisões que apontam para um título ou episódio |
| `offer_downloads_open_target` (único) | um pedido aberto por `(source_id, offer_key_version, offer_key, target_title_id, target_scope_key)` |
| `offer_downloads_open_source`, `_open_title` | pedidos abertos por fonte e por título |
| `offer_downloads_closed_history` | poda dos pedidos fechados |

Toda consulta exige `sourceId`. Não há visão global entre fontes no P0.

**Leituras do upstream** (só leitura, em lote, fatiadas abaixo de 32 766 binds no SQLite e de 65 535 no PostgreSQL). Os planos de execução são verificados nos dois motores na implementação (`PSC-25` e `PSC-30`).
- **Forma de busca:** uma leitura por faceta (filmes, séries e anime), pelo índice `idx_title_search_terms_facet_match_term` (`crates/scryer/src/db/migrations/0250_title_search_spelling_columns.sql:57`; PostgreSQL `:43`), com busca por `(facet, match_term)`: os termos vão também numa lista `IN` ao lado da junção, para o PostgreSQL buscar pelas duas colunas qualquer que seja a ordem da junção (emenda 3.6). **Chaves pela forma do upstream** (desvio aprovado na `PSC-25b2a`, emenda 3.6): `match_term` é gravado por `title_match_form` (`crates/scryer-domain/src/title_spelling.rs`), que tira o ano final de um nome quando ele é o ano do título. O coletor deriva as chaves da oferta pela mesma função, aplicada a `title_normalized`: a forma inteira, que casa com qualquer `match_year`, e, quando a forma termina em ano, a forma sem ele, que só casa com `match_year` igual a esse ano **e** com `literal_term` igual à forma inteira (emenda 3.6). `literal_term` é a forma de busca do nome antes de a projeção tirar o ano, então a igualdade prova que o ano saiu da própria grafia do título local; um título de mesmo ano cujo nome nunca trouxe o ano (a série `Meridian` de 2001 para a oferta `Meridian 2001 S01E01`) não é achado nem contado por essa chave. Assim um título local `Tide Chart 2023` de 2023 é achado pela oferta `Tide Chart 2023` e por `Tide Chart (2023)`, e um número que é parte do nome continua achado pela forma inteira. **Filtro `term_kind`** (desvio aprovado): só contam as linhas `term_kind IN ('name', 'alias', 'tagged_alias')`, como nas vias exatas do upstream (`media/titles/store.rs`); as linhas `*_token` são palavras soltas de um nome e inflariam a contagem, e as linhas `sort_title` e `slug` também ficam de fora. Só contam os nomes do próprio título (`derived` falso), não os derivados pela projeção. A leitura deduplica `(chave, title_id)`, detecta a saturação somando as três facetas e corta a contagem em 6. Numa chave saturada, uma segunda leitura por faceta escolhe os candidatos elegíveis por evidência (IMDb, ano exato, ano ausente, ano ±1) e depois por `title_id`, deixando fora ano a 2 ou mais de distância e, no Anime, tipo incompatível ([seção 12](#12-comparação)).
- **IMDb do `tvg-id`:** `WHERE source = 'imdb' AND LOWER(external_id) IN (…)`, nos dois motores, pelo índice `idx_title_external_ids_source_value_nocase (source, LOWER(external_id))` (`0301_title_external_id_value_lookup.sql:7`, nos dois). Só para oferta de filme. **Chaves** (emenda 3.4, D6): o `tvg-id` canônico só é IMDb quando é exatamente `tt` seguido de 7 a 10 dígitos; a consulta usa duas chaves, essa forma em minúsculas e os mesmos dígitos sem o prefixo, sem tirar zeros. O IMDb guardado casa em minúsculas, **sem aparar espaços**, por igualdade exata com uma das chaves, a mesma leitura de `LOWER(external_id) IN (…)` (`ImdbKeys` em `catalog_sources/compare.rs`, a mesma regra no coletor e no comparador). Um valor legado com espaço ou tabulação não casa em nenhum dos dois lados; um valor só de espaços conta como ausente. `source` é gravado em minúsculas, `'imdb'` (`normalized_external_id_entries` em `media/titles/store.rs`). **IMDb legado** (desvio aprovado na `PSC-25b2a`, emenda 3.6): a coluna `titles.imdb_id` entra na descoberta e na relação, pelo índice `idx_titles_imdb_id_nocase (LOWER(TRIM(imdb_id))) WHERE imdb_id IS NOT NULL` (`crates/scryer/src/db/postgres/migrations/0328_catalog_owned_probe_indexes.sql`; baseline SQLite `0341_baseline.sql`), com a igualdade sem aparar como filtro residual (`LOWER(imdb_id)`); ela é o IMDb do próprio título em qualquer faceta, e um título achado pelas duas colunas conta uma vez. **Dono do IMDb:** um filme possui o IMDb de qualquer `external_kind`; uma série só `''` ou `'series'`, porque guarda também os IDs dos filmes mapeados (`external_ids_support_title_hydration`); um título Anime lido como filme (seção 12) possui qualquer kind. A leitura traz no máximo 6 títulos distintos por chave, em SQL, e a aplicação corta a contagem em 6; com 6 ou mais, vale a regra de saturação da [seção 12](#12-comparação). A leitura do IMDb dos títulos listados filtra `source = 'imdb'` em SQL. As chaves vão também numa lista `IN` em cada um dos dois ramos, como na forma de busca, para os dois índices serem buscados pela chave qualquer que seja a ordem da junção (emenda 3.6).
- **Episódios:** pelo índice `idx_episodes_title (title_id, season_number)` (`crates/scryer/src/db/migrations/0004_catalog_core.sql:78`; `crates/scryer/src/db/postgres/baselines/0341_baseline.sql:3458`), com busca pelas duas colunas. `season_number` e `episode_number` são `TEXT` no upstream. A hidratação grava o decimal de um inteiro (`catalog/workflow/collections.rs`, `to_string()` do número), mas um episódio criado à mão guarda o número como veio, só aparado (`create_episode` em `catalog/workflow/collections.rs`, `helpers.rs`, `shows/store.rs`), então `01` pode estar gravado; a busca do upstream é por igualdade de texto (`find_episode_by_title_and_numbers_query`). O coletor (emenda 3.6) lê cada série listada com os números da própria oferta, por uma lista de linhas `(title_id, grafias da temporada, grafias do episódio)`, sem produto cruzado entre as temporadas e os episódios do lote. Cada número é procurado em três grafias: o decimal e o decimal com um e com dois zeros à esquerda (`1`, `01`, `001`). O limite é de **dois zeros**; a linha lida é conferida em memória pelo valor decimal. o número do episódio é filtro residual dentro da temporada. Os `title_id` e as grafias das temporadas vão também em listas `IN`, como na forma de busca, para o índice ser buscado pelas duas colunas qualquer que seja a ordem da junção (emenda 3.6). Um número guardado fora dessas grafias (três ou mais zeros, ` 1`, sinal, texto) não é achado por número; o episódio só aparece quando um `accept` o nomeia, com `-1` (`UNNUMBERED_EPISODE`) no número que não é lido.
- **Numeração de lançamento:** quando o par escrito não existe, o coletor lê as pontes `TmdbRelease` de `title_anime_numbering_bridges` e só admite as que a configuração de numeração do título (tags) aceita; o episódio traduzido só é lido se a temporada literal não tem episódio regular (até duas leituras a mais por lote).
- **Posse de filme:** pelo índice `idx_media_files_title_path_size (title_id, file_path, size_bytes, id)` (`0376_media_files_title_size_covering_index.sql:6-8`, nos dois motores), que substituiu `idx_media_files_title_path`. A classe de resolução de cada arquivo vem de `video_width` e `video_height` da linha, pela PK, como o upstream rotula (`crates/scryer-application/src/media/release_labels.rs:121-137`, por largura ou altura); 1440p conta como 1080p e 4320p como 2160p, o que não muda nenhuma comparação com as classes da oferta. **Posse de episódio:** pelo índice `idx_file_episode_map_episode (episode_id)` (`0005_release_policy_workflow.sql:145`; baseline PostgreSQL `:3460`).
- **Visão consistente** (desvio aprovado na `PSC-25b2a`, emenda 3.6): todas as leituras de um lote ao upstream, das três facetas, de todas as fatias, dos títulos, dos episódios e da posse, rodam em **uma** transação de leitura: no PostgreSQL `BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY`, no SQLite uma transação adiada, cujo snapshot o WAL fixa na primeira leitura. Um título ou episódio apagado no meio do lote é lido inteiro, com os arquivos que tinha, e nunca vira `NoLinkedFile`.

## 7. Leitura consistente

Uma página é **uma instrução** que lê juntos o estado do snapshot e as linhas. No PostgreSQL em `READ COMMITTED`, cada instrução vê um único snapshot do banco. Forma da fila de revisão:

```sql
SELECT s.id, s.comparison_status, s.comparison_run, s.comparison_completed_at,
       s.owned_count, s.missing_count, s.version_differs_count, s.not_in_catalog_count, s.uncertain_count,
       m.offer_id, m.sort_key, m.verdict, m.reason_code, m.candidates_json, m.comparison_run AS row_run,
       o.title_raw, o.year, o.season_number, o.episode_number, o.resolution, o.video_codec
  FROM ps_catalog_source_snapshots s
  LEFT JOIN ps_catalog_matches m
         ON m.snapshot_id = s.id AND m.in_review = 1 AND m.candidates_json <> '[]'
        AND (m.sort_key, m.offer_id) > (:after_key, :after_id)            -- omitted on the first page
        AND NOT EXISTS (SELECT 1 FROM ps_catalog_review_decisions d
                         WHERE d.source_id = s.source_id AND d.offer_key = m.offer_key
                         OFFSET 0)                                    -- OFFSET 0 on PostgreSQL only
  LEFT JOIN ps_catalog_offers o ON o.id = m.offer_id
 WHERE s.source_id = :source_id AND s.status = 'active'     -- next pages: s.id = :cursor_snapshot_id AND s.status = 'active'
 ORDER BY m.sort_key, m.offer_id
 LIMIT :limit;
```

- **Anti-join da fila** (emenda 3.7): no PostgreSQL, o `OFFSET 0` impede o planejador de transformar o `NOT EXISTS` em anti-join, e ele fica um subplano por linha que sonda a PK `(source_id, offer_key)`. Sem isso, com mais decisões do que linhas, o planejador lia todas as decisões da fonte por `decisions_recent` a cada página. O SQLite já executa a subconsulta correlacionada. Custo conhecido: o anti-join tira da fila, na hora, a linha cuja chave recebeu decisão, mas a linha continua com `in_review = 1` na projeção até uma rodada reescrevê-la; essas linhas são puladas com uma sondagem à PK cada, O(D) por página, onde D são as decisões ainda não cobertas por rodada; a medição fica para a `PSC-30`.
- **Nenhuma linha:** a fonte não tem snapshot ativo (primeira página: lista vazia) ou o snapshot do cursor deixou de ser ativo (`CATALOG_COMPARISON_CURSOR_STALE`).
- **Uma linha com `m` nulo:** página vazia. O estado vem da mesma linha.
- **Cursor:** opaco, leva `(snapshot_id, comparison_run, sort_key, offer_id)`. Se o `snapshot_id` ou o `comparison_run` lidos diferem dos do cursor, a resposta é `CATALOG_COMPARISON_CURSOR_STALE` e as linhas são descartadas.
- **Resposta:** sempre traz, em `comparison`, `snapshotId`, `status`, `run`, `completedAt` e `failureReason` (só com `failed`) lidos nessa instrução (emenda 3.11). Quando devolve contagens, elas vêm da mesma instrução que a página e o status, nunca de leitura separada, e só com `complete`; fora disso, a resposta diz que estão sendo recalculadas. Em qualquer status, as linhas com `row_run` (o `comparisonRun` de cada item) diferente do `run` do estado são de uma rodada anterior, e a resposta marca a página como parcial (`partial`): uma rodada que falha no meio deixa linhas das duas rodadas sob `failed` (emenda 3.7).

A lista por veredito e o plano usam a mesma forma. A lista de ofertas (sem comparação) usa a mesma forma, com cursor `(snapshot_id, title_normalized, id)` e `CATALOG_SOURCE_PAGE_CURSOR_STALE`. Limites de página: ofertas e comparações têm padrão 100 e máximo 200; snapshots, 20 e 100; decisões, 50 e 100.

## 8. Transações

**Recuperar (obrigatória, na partida).** Roda junto da reconciliação do upstream (`crates/scryer/src/main.rs:2155-2172`), mas não é melhor esforço: enquanto não concluir, a área recusa sincronizações com `CATALOG_SOURCE_RECOVERY_PENDING`, e o job tenta de novo a cada tick. Numa transação:
1. `UPDATE ps_catalog_source_snapshots SET status = 'failed', failure_reason = 'CATALOG_SOURCE_SYNC_INTERRUPTED', completed_at = :now WHERE status = 'building'`.
2. `UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending' WHERE status = 'active' AND comparison_status = 'running'`. A comparação recomeça do zero. Um backup restaurado passa por essa mesma partida.

**Sincronizar** (ponto de entrada único `CatalogSourceSyncService::run(source_id, trigger, input)`, usado pelo job, pelo botão e pelo upload). Recusas antes do passo 3, nesta ordem e sem escrita: `CATALOG_SOURCE_ID_INVALID` (emenda 3.10); `CATALOG_SOURCE_RECOVERY_PENDING`; `CATALOG_SOURCE_SYNC_IN_PROGRESS` (trava em processo ocupada); `CATALOG_SOURCE_NOT_FOUND`; `CATALOG_SOURCE_ARCHIVED`; com gatilho `schedule` em fonte desabilitada, saída silenciosa; `CATALOG_SOURCE_URL_REQUIRED` (sincronização sem upload de fonte de upload); e, num upload, `CATALOG_SOURCE_UPLOAD_ORIGIN_URL` (fonte de URL) e `CATALOG_SOURCE_BODY_TOO_LARGE` (acima de 64 MiB, [seção 13](#13-limites)), emenda 3.10.
1. Tentar a trava em processo da fonte, sem esperar.
2. **Reivindicar** (transação curta): trava da fonte; refazer as checagens acima; `last_generation = last_generation + 1`; `INSERT` do snapshot com `status = 'building'` e a `url_revision` lida. Antes do `INSERT`, sob a trava, a reivindicação lê o `building` da fonte; como quem reivindica tem a trava em processo e só há uma instância ([seção 2](#2-premissa-de-instância-única)), esse `building` é órfão e falha pelo CAS do passo 6 com `CATALOG_SOURCE_SYNC_INTERRUPTED`, na mesma transação, e a reivindicação segue (emenda 3.8); uma violação de unicidade que ainda ocorra no `INSERT` é erro de repositório (emenda 3.5). `url_revision` sobe quando a URL ou a política de rede mudam. Desabilitar não cancela uma sincronização em voo.
3. **Ler e gravar em lotes.** Streaming com limites ([seção 13](#13-limites)). Cada entrada é saneada antes do bind ([seção 10](#10-segredos-e-rede)). A cada 1 000 entradas aceitas, uma transação: trava da fonte; `SELECT status … WHERE id = :b` precisa devolver `building`, senão a sincronização para; `INSERT` das ofertas em lote. `duplicate_ordinal` vem de um contador em memória por `offer_key`.
4. **Fim da leitura.** Calcular `key_fingerprint`. Recusas: `CATALOG_SOURCE_EMPTY`, `CATALOG_SOURCE_TRUNCATED`, e `CATALOG_SOURCE_MASS_WITHDRAWAL` quando `entries_accepted` cai abaixo de 50% do `entries_accepted` do snapshot ativo e não veio `allowMassWithdrawal`.
5. **Ativar** (transação curta, custo fixo): trava da fonte; a fonte não pode estar arquivada e `url_revision` tem de ser igual à do snapshot (senão `CATALOG_SOURCE_SYNC_SUPERSEDED`, pelo passo 6). Depois:
   - `UPDATE … SET status = 'superseded', superseded_at = :now WHERE source_id = :s AND status = 'active'`;
   - `UPDATE … SET status = 'active', entries_*, rejections_json, duplicate_entries, bytes_read, key_fingerprint, completed_at = :now, activated_at = :now, comparison_status = 'pending' WHERE id = :b AND status = 'building'`, que tem de afetar 1 linha, senão rollback;
   - na fonte: `last_sync_at`, `last_sync_outcome = 'activated'`, `last_sync_reason = NULL`, `last_sync_generation`, `last_sync_entries_accepted`, `last_sync_entries_rejected`; e `next_sync_at = :now + intervalo` só se a fonte está habilitada.
   O evento `CatalogSourceSnapshotActivated` sai depois do commit.
6. **Falhar** (qualquer passo depois de 2): trava da fonte; `UPDATE … SET status = 'failed', failure_reason = :code, completed_at = :now, entries_*, bytes_read WHERE id = :b AND status = 'building'`. **Só se esse CAS afetou 1 linha**, a mesma transação grava `last_sync_*` na fonte e, se a fonte não está arquivada nem desabilitada e a `url_revision` ainda é a do snapshot, `next_sync_at = :now + min(intervalo, 15 min × 2^n)`, com `n` = falhas seguidas entre os 6 snapshots mais recentes. Esses 6 são os anteriores ao snapshot que acabou de falhar, do mais novo para o mais velho, e a contagem para no primeiro que não falhou (emenda 3.5). O evento `CatalogSourceSyncFailed` sai só nesse caso. O código é o da recusa, nunca o texto do erro.

A sincronização sempre ativa um snapshot novo, mesmo com as mesmas chaves. É simples e correto. O custo é regravar as ofertas e recomparar a cada intervalo.

**Podar** (fase do job, em rodízio por fonte, orçamento de 50 000 ofertas por tick):
1. Escolher pelo `snapshots_to_purge` o próximo snapshot terminal com `source_id` maior que o último atendido. O cursor de rodízio fica em memória e volta ao início ao fim da lista.
2. Em transação, com a trava da fonte: `DELETE FROM ps_catalog_offers WHERE id IN (SELECT id FROM ps_catalog_offers WHERE snapshot_id = :s ORDER BY ordinal LIMIT 5000)`. As comparações vão junto por `CASCADE`. O estado do snapshot não volta, então repetir é seguro.
3. Lote vazio, inclusive em snapshot que nasceu sem ofertas → `offers_purged_at = :now`. Um lote com menos de 5 000 ofertas também marca `offers_purged_at` na mesma transação, porque nada sobrou (emenda 3.5).
4. Na mesma volta do rodízio, mesmo sem ofertas pendentes: apagar os snapshots da fonte além dos 30 mais recentes que estejam `superseded` ou `failed` com `offers_purged_at` preenchido, até 100 por vez. O teto de 30 é de convergência: resumo com ofertas ainda por podar fica até a poda chegar. O snapshot ativo e o `building` nunca são podados, e a poda não toca decisões. Além do marcador, o resumo só sai se não resta oferta do snapshot (`NOT EXISTS` servido por um índice de ofertas que começa em `snapshot_id`), então apagar um resumo nunca leva ofertas pelo `CASCADE` (emenda 3.5).

**Comparar** (fase do job). Um único executor por fonte, pela trava em processo de comparação, separada da trava da sincronização; ocupada, a fonte fica para o tick seguinte, sem escrita. Uma rodada maior que o orçamento do tick termina o tick em `running`. **Políticas:** um snapshot `complete` com `comparison_policy_version` nula ou diferente da atual volta a ser devido, sem passar por `pending`. **Continuação:** o agendador dispara outra passagem em seguida se, sem cancelamento, sobra fonte sem erro a atender e a passagem gravou um lote com ofertas em fonte sem erro ou acabou de adiar uma fonte por erro; a adiada espera o próximo intervalo. **Rodízio e orçamento** (emenda 3.9): o tick lê uma vez os snapshots devidos, por `source_id`, e os atende em ordem até o orçamento de 50 000 ofertas, cobrado de toda oferta lida, na leitura do lote, comparada ou não: um lote cuja coleta ou validação falha, um write recusado e um CAS perdido também consomem. Uma fonte só começa se cabe um lote inteiro no que resta. O tick seguinte retoma **na** primeira fonte que o orçamento não alcançou, ou **depois** da fonte cuja rodada o esgotou, para que nenhuma fonte seja pulada e uma fonte grande não segure as outras. O cursor do rodízio fica em memória: um reinício só recomeça o rodízio. Facetas desativadas também são comparadas; o filtro fica na leitura do plano ([seção 9](#9-plano-de-aquisição-em-dry-run)). Um erro de repositório no meio da rodada é contado, a rodada fica `running` e o tick passa à fonte seguinte, se ainda cabe um lote no saldo do orçamento.
1. **Começar ou continuar** (snapshots ativos com `comparison_status IN ('pending', 'running')`, ou `complete` com versão de política nula ou diferente). Com `running`, a passagem **continua a mesma rodada**: lê `run` e `cursor` gravados e segue no passo 2, com o mesmo CAS. Recomeça do zero só a rodada nova, a partir de `pending` (inclusive o que a recuperação da partida devolve a `pending`) ou de `complete` com versão de política nula ou diferente. Rodada nova, em transação: trava da fonte; `UPDATE … SET comparison_status = 'running', comparison_run = comparison_run + 1, comparison_cursor = 0, owned_count = 0, … , uncertain_count = 0 WHERE id = :s AND status = 'active' AND comparison_status = 'pending'` (ou `complete` com versão de política nula ou diferente). Guardar `run` e `cursor = 0`.
2. **Lote, fora de transação:** ler 1 000 ofertas com `ordinal > :cursor`, as decisões das chaves do lote e os fatos do catálogo local em lote, inclusive os alvos de `accept`, e calcular os vereditos pela função pura. Ler as decisões fora da trava é seguro: toda decisão nova volta o snapshot a `pending` (abaixo), e o CAS do passo 3 então falha.
3. **Lote, transação:** trava da fonte; `UPDATE … SET comparison_cursor = :ultimo_ordinal, owned_count = owned_count + :d_owned, … WHERE id = :s AND status = 'active' AND comparison_status = 'running' AND comparison_run = :run AND comparison_cursor = :cursor` tem de afetar 1 linha, senão rollback e a rodada termina. Depois, upsert das comparações com `comparison_run = :run`.
4. **Fim:** não resta oferta depois do cursor; mesmo CAS do passo 3, com `comparison_status = 'complete'`, `comparison_completed_at` e `comparison_policy_version`, e o fechamento só pega se nenhuma oferta tem `ordinal > :cursor` (`NOT EXISTS`). A fase tenta fechar quando o passo 2 não achou ofertas, logo depois de gravar um lote curto e, sem orçamento para outro lote, depois do último lote cheio, sem ler um lote a mais: uma rodada que termina no múltiplo exato do orçamento fecha no mesmo tick, e, com ofertas restantes, segue `running` para o tick seguinte (emenda 3.9). As contagens já estão somadas, sem varrer a projeção. Evento `CatalogSourceComparisonCompleted`, depois do commit e só quando o CAS pegou.
5. **Falha:** mesmo CAS, com `comparison_status = 'failed'` e `comparison_failure_reason`, escolhido pelo tipo do erro, nunca pelo texto: o coletor recusou o lote por tamanho (`CATALOG_COMPARISON_BATCH_TOO_LARGE`), não leu o catálogo local (`_LOCAL_READ_FAILED`) ou devolveu fatos inconsistentes ou em número diferente das ofertas (`_LOCAL_FACTS_INCONSISTENT`); uma decisão gravada que a rodada não aplica (`_DECISION_INVALID`); ou uma linha calculada fora do seu domínio, como um id do catálogo local que as tabelas do upstream aceitam e a projeção recusa (`_ROW_INVALID`, emenda 3.9). Nenhuma linha do lote é gravada. Uma nova ativação, uma decisão ou o pedido de recalcular a reabre.

**Recalcular a pedido:** trava da fonte; `comparison_status = 'pending'` no snapshot ativo.

**Mudança de numeração** (`PSC-107`): episódio criado ou renumerado (com temporada e número; só mudar a grafia não conta) e ponte alterada são gravados em `ps_catalog_numbering_changes` na mesma transação da escrita, se existe fonte não arquivada. Assentar (lotes de 500 registros) volta a `pending` só comparações `complete` ou `running` cujo snapshot ativo tem oferta afetada, por nome do título ou por `accept` de título sem episódio, e apaga os registros. Com passagens sobrepostas, a última a terminar assenta; o job assenta o que sobrou e não espera passagens abertas por mais de 6 h. Outras mudanças no catálogo local, como um arquivo novo, não disparam nada: a tela mostra a idade da comparação e o botão.

**União de episódios em dobro** (`PSC-109`): a transação que une move `target_episode_id` das decisões e `target_episode_ids` dos pedidos para o episódio que fica, recalculando `target_scope_key`. Uma reserva ainda em submissão adia só a união que removeria um episódio citado por ela. Se dois downloads abertos da mesma oferta passariam a ter o mesmo alvo, a união desses episódios é adiada.

**Decidir** (`decideCatalogOffer(sourceId, offerKey, decision, targetTitleId?, targetEpisodeId?)`). Tudo numa transação, sob a trava da fonte, sem cálculo de veredito:
1. Fonte arquivada → `CATALOG_SOURCE_ARCHIVED`. Sem oferta com a chave no snapshot ativo → `CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE`. Alvo inexistente, ou episódio de outro título → `CATALOG_SOURCE_DECISION_TARGET_INVALID`.
2. `INSERT … ON CONFLICT (source_id, offer_key) DO UPDATE`, que substitui a decisão anterior na mesma instrução. `offer_title` é o `title_normalized` da oferta de menor `duplicate_ordinal` com a chave.
3. `UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending' WHERE source_id = :s AND status = 'active'`.
4. **Desfazer** (`clearCatalogOfferDecision`): trava da fonte; fonte não arquivada; apagar a linha da decisão; passo 3. São linhas do fork, não dado do usuário.

**Debounce:** decidir não recalcula nada. O sinal é `comparison_status = 'pending'`, que decidir e desfazer gravam na mesma transação da decisão; nada depende da hora da última decisão. A rodada nova só começa no tick seguinte e cobre todas as decisões feitas enquanto o snapshot esperava. Uma decisão durante `running` encerra a rodada no próximo CAS, e a seguinte cobre tudo. Enquanto isso, a fila reflete a decisão pelo anti-join da [seção 7](#7-leitura-consistente), e o plano fica vazio até `complete` ([seção 9](#9-plano-de-aquisição-em-dry-run)).

**Arquivar** (`archiveCatalogSource`), transação curta: trava da fonte; `archived_at`, `archived_by_user_id`, `enabled = 0`, `next_sync_at = NULL`; o `building` da fonte vira `failed` (`CATALOG_SOURCE_ARCHIVED`), e o `active`, `superseded`. A fonte sai na hora da sincronização, da comparação e do plano. As decisões ficam, e as ofertas são podadas depois. **Desarquivar** limpa `archived_at` numa transação e segue a origem da fonte: a de URL volta com `enabled = 1` e `next_sync_at = :now`; a de upload volta com `enabled = 0` e `next_sync_at = NULL`, porque só sincroniza com um arquivo enviado (emenda 3.8).

**Agenda** (emenda 3.5): criar uma fonte habilitada sem `next_sync_at`, habilitá-la ou editar uma fonte habilitada sem agenda grava `next_sync_at = :now`, uma fonte habilitada com agenda a mantém, e criar ou deixar uma fonte desabilitada limpa `next_sync_at`.

### 8.1 Precedência da decisão

Para cada oferta, a decisão de `(source_id, offer_key)` vem antes de qualquer heurística:
- `accept` → o alvo é o da decisão, com confiança 100. O veredito sai da posse do alvo (`owned`, `missing` ou `version_differs`). Se o alvo sumiu, o veredito é `uncertain` com `CATALOG_SOURCE_COMPARE_TARGET_REMOVED`, confiança 100 e `target_title_id` nulo, e a decisão fica. O tipo do **título alvo**, não o da oferta, decide o ramo (emenda 3.4, D6): alvo filme lê a posse do filme, mesmo com oferta de episódio ou `kind = 'unknown'`, e um episódio decidido para um filme conta como alvo removido; alvo série lê o episódio da decisão ou, na falta, a temporada e o episódio da oferta, e sem eles é `uncertain` com `CATALOG_SOURCE_COMPARE_EPISODE_UNKNOWN`, o alvo e confiança 100. Posse desconhecida dá `uncertain` com `CATALOG_SOURCE_COMPARE_POSSESSION_UNKNOWN`.
- `reject` → `not_in_catalog`, fora do plano e da revisão.
- `ignore` → veredito pela heurística, fora do plano e da revisão.

`in_review = 1` só para `uncertain` sem decisão e com ao menos um candidato. `in_plan = 1` só para `missing` ou `version_differs` sem decisão `reject` ou `ignore`. A faceta não entra em `in_plan`: ela é filtrada na leitura do plano.

## 9. Plano de aquisição em dry-run

`catalogAcquisitionPlan(sourceId, limit, cursor)` usa a forma da [seção 7](#7-leitura-consistente) sobre `matches_plan`, paginada em SQL e **não persistida**. **Só lista itens com `comparison_status = 'complete'`.** Diferenças na junção de `m`:
- `AND s.comparison_status = 'complete'`: com `pending`, `running` ou `failed`, a instrução devolve só a linha do snapshot, e a resposta é a lista vazia com o estado e `warning: COMPARISON_INCOMPLETE` (recálculo). Toda decisão e todo desfazer gravam `pending`, então o plano nunca mostra linha calculada antes de uma decisão, inclusive no desfazer de um `accept`;
- `AND m.target_facet NOT IN ('anime', …)`: as facetas desabilitadas vêm de `disabled_facets()`, lido uma vez por requisição. Facetas são enum fechado e entram como literais. Sem faceta desabilitada, o predicado some.

O filtro de faceta é residual sobre `matches_plan`; o plano não consulta decisões, porque `in_plan` já as aplicou na rodada. Uma página percorre as linhas puladas até achar `limit` itens. No pior caso, com uma faceta desabilitada dominante, isso é proporcional às linhas `in_plan` da faceta (até 500 000) e é medido na `PSC-30`. Item de faceta desabilitada nunca sai como elegível. A fila de revisão e a lista por veredito não filtram facetas: são fatos sobre a lista, e só o plano é escolha (emenda 3.11).

Cada item traz a oferta (só campos textuais), o `title_id` do alvo, o veredito e o motivo. Os nomes vêm numa leitura por ID. A resposta leva o estado da [seção 7](#7-leitura-consistente). Várias ofertas para o mesmo alvo aparecem juntas. Ler o plano não executa download.

### 9.1 Download de ofertas

`PSC-101`. O operador liga a aquisição por fonte (`configureCatalogSourceAcquisition(id, enabled, connections)`, 1 a 50 conexões; a resposta traz `acquisitionEnabled` e `acquisitionConnections`) e pede as ofertas (`downloadCatalogOffers`, até 50 por chamada e 50 episódios por alvo). Regras:
- Só fonte de URL, não arquivada e com a aquisição ligada; a oferta tem de ser do snapshot ativo. O vínculo efetivo é o alvo do `accept` ou, sem decisão, o alvo da rodada atual; com `reject`, `ignore` ou sem alvo não há vínculo, e o pedido precisa nomear o alvo. Alvo diferente do vínculo é recusado, assim como título de faceta desabilitada (`SETTINGS_FACET_DISABLED`).
- O pedido é reservado em `ps_catalog_offer_downloads` antes de ir à fila HTTP. Se já há reserva aberta e o job está ativo, a resposta é `EXISTING`; se a fila confirma que o job terminou ou não existe, a reserva é encerrada e tenta-se outra; sem essa confirmação, o pedido é recusado. Desligar a aquisição ou arquivar a fonte recusa o que ainda não começou.
- A URL vem da playlist, lida na transferência ou já em cache na memória (uma nova tentativa após recusa do link relê), e nunca é gravada; a fila guarda `ps:catalog-offer:<download_id>`.
- As retentativas de link desistem após 20 esperas ou 2 h; uma recusa definitiva encerra a tentativa na hora.
- A importação usa o título e os episódios do pedido e mantém a origem na pasta de download; destino ocupado é recusado com `IMPORT_OFFER_DESTINATION_OCCUPIED`, e oferta não vai sozinha para a blocklist.

## 10. Segredos e rede

**Garantia do P0, delimitada** **[decisão do dono D5, pendente; esta redação é o padrão provisório]**:
- **(a)** Nada da URL de oferta é persistido, nem hasheado, nem decomposto: nada de host, extensão, ID de caminho, logo ou forma. A URL vive só em memória, num tipo com `Debug` e `Display` redigidos. **Exceção estreita** (emenda 3.11): a classificação do tipo da oferta pode ler a forma do caminho e a extensão em memória; só o tipo resultante (`movie`, `episode` ou `unknown`) é persistido e exposto, e, da mesma classificação, só a contagem de canais ao vivo deixados de fora (`CATALOG_SOURCE_ENTRY_LIVE_CHANNEL` em `rejections_json`, um número, sem texto da URL); o motivo da classificação não é persistido nem exposto.
- **(b)** Antes do bind, cada campo de texto da entrada é comparado com três conjuntos de componentes sensíveis: os das URLs da própria entrada, os da URL de configuração da fonte junto com os das URLs de guia do cabeçalho `#EXTM3U` (`url-tvg`, `x-tvg-url`), e o conjunto em memória das credenciais já vistas na mesma sincronização. Ao atingir 1 024 credenciais distintas, a sincronização **falha** com `CATALOG_SOURCE_TOO_MANY_CREDENTIALS` e o `building` vira `failed` (passo 6 de Sincronizar); nada é descartado em silêncio. Componentes sensíveis (emenda 3.3): **credenciais** são usuário e senha do userinfo, os segmentos de usuário e senha da forma Xtream com prefixo (`/{movie|series|live}/{u}/{p}/{id}[.ext]`, com `id` numérico), e o valor de query cuja chave, sem diferenciar maiúsculas, é `u`, `user`, `username`, `login`, `p`, `pass`, `passwd`, `password`, `pwd`, `token`, `access_token`, `auth`, `key`, `apikey`, `api_key`, `secret`, `sig`, `signature`, `hash`, `session` ou `sid`; valem a partir de 4 caracteres, e só as das URLs de stream entram no conjunto da sincronização e contam para o teto, pela identidade do valor canônico inteiro, com no máximo duas formas guardadas (crua e decodificada, em minúsculas). Os dois primeiros segmentos da forma Xtream **sem prefixo** (`/{u}/{p}/{id}[.ext]`, com `id` numérico, quando o parser a reconhece) valem a partir de 6 caracteres, só para os campos da própria entrada, e não contam para o teto: a forma é ambígua (`/catalog/2024/123.ts`). Os **demais valores de query** e o **fragmento** valem a partir de 8 caracteres, só para os campos da própria entrada, e não contam para o teto. As agulhas da URL de configuração e das URLs de guia do cabeçalho, de qualquer classe, valem para todas as entradas e ficam fora do teto; as do logo e do referrer de uma entrada valem só para ela. O valor de query é tomado inteiro, e `+` conta como espaço na forma decodificada. A comparação não diferencia maiúsculas e usa as formas crua e percent-decodificada dos dois lados. Campo que contém um deles é gravado como `NULL` e contado (`CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`), e os valores técnicos canônicos (resolução, codec e dicas de áudio) só são lidos do texto que sobra depois do saneamento: um campo anulado não deixa valor técnico (emenda 3.11). Se o título ficaria vazio, a entrada é rejeitada. Esse código em `rejections_json` conta **campos** (cada campo anulado, ou o título da entrada rejeitada); `entries_rejected` conta **entradas**. Nada é verificado depois de gravado.
- **(c)** O nome da fonte é recusado na criação e na edição (inclusive quando muda a URL) se contiver componente sensível da URL de configuração (`CATALOG_SOURCE_NAME_CONTAINS_SECRET`).
- **(d)** Erro de transporte nunca é formatado nem registrado com a cadeia de causas. Ele vira código e fatos tipados uma vez, na fronteira (`OutboundDestinationError`, `crates/scryer-outbound-http/src/lib.rs:1219`; `reqwest::Error::is_*`; status HTTP).

**Fora da garantia:** metadado de uma entrada que repete uma credencial que só aparece pela primeira vez numa entrada posterior; segredo em representação não reconhecível (base64, segmento de caminho genérico, menos de 4 caracteres); segmento da forma Xtream sem prefixo, assinatura de CDN ou valor de query fora da lista fechada repetidos em **outra** entrada (só são barrados nos campos da própria entrada); credencial com espaço grafada com `+` num campo de metadados (o campo só é percent-decodificado); URL de guia com vírgula dentro do valor, que é cortada na vírgula; o log DEBUG da biblioteca de transporte com esquema e autoridade do destino (host e porta; userinfo é recusado antes), emenda 3.8. Limites conhecidos: token distinto por entrada numa chave da lista fechada (`?token=…`) conta para o teto, e a 1 024ª identidade falha a sincronização com `CATALOG_SOURCE_TOO_MANY_CREDENTIALS` (D5); o saneamento recebe a oferta e as credenciais da entrada como argumentos independentes, e é o montador do snapshot que garante o par correto. Esses podem chegar a uma tabela `Export` e ao backup.

**Aceite (`PSC-30`):** zero ocorrências de usuário e senha sintéticos em logs, eventos, erros, respostas e colunas, para os casos cobertos por (a)-(d): componentes sensíveis com 4 ou mais caracteres, crus ou percent-decodificados, em qualquer caixa, vindos da mesma entrada, da URL de configuração ou de entrada anterior; e lista com 1 024 credenciais distintas falhando com o código, sem gravar ofertas ativas.

**URL da fonte:** cifrada com `encrypt_value(…, require_key = true)` (`crates/scryer-infrastructure-crypto/src/config.rs:42`). Sem chave → `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`. Credencial em userinfo é recusada (`CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS`). A API expõe só `hasUrl: Boolean` e o nome; a URL entra marcada como segredo e nunca volta, nem cifrada, com uma exceção: o erro de sintaxe de uma operação GraphQL malformada repete a linha da operação, e com ela a URL, só para quem enviou a requisição, sem entrar em log (emenda 3.10).

**Rede:** só destino público (`is_public_http_ip`, em `crates/scryer-outbound-http/src/lib.rs`, a regra única do fork desde a `PSC-57`), pela guarda da própria área (`DestinationGuard` com a política `PublicAddresses`, em `crates/scryer-application/src/catalog_sources/fetch.rs`): em cada salto, o endereço literal ou a resposta DNS inteira, resolvida dentro do prazo, passa pela política, com o IPv4 mapeado normalizado e as faixas não públicas recusadas. Cada salto usa um cliente novo de `direct_pinned_reqwest_client_with_decoding` (`crates/scryer-outbound-http/src/lib.rs`), sem proxy e sem redirect automático, fixado nos endereços que a guarda validou. Redirect revalidado a cada salto, até 3 (emenda 3.8). Componentes de um `Location` não entram nos conjuntos de (b) e nunca são registrados pela área; o log DEBUG da biblioteca de transporte pode registrar o esquema e a autoridade (host e porta) do destino seguido, nunca userinfo, caminho nem consulta (veja "Fora da garantia" acima). Sem cabeçalho de credencial, cookie, `If-None-Match` ou `If-Modified-Since`. Nada da resposta HTTP é guardado.

## 11. Chave de oferta (identidade fraca)

`offer_key = blake3_identity_hex(HashDomain::CatalogSourceOfferKey, tupla)` (`crates/scryer-application/src/helpers.rs:471`). Cada campo da tupla vira `<bytes>:<valor>`, e campo ausente vira `~`, na ordem: `key_version` (1), `kind`, `title_normalized`, `year`, `season_number`, `episode_number`, `tvg_id` canônico (aparado, minúsculo, `[a-z0-9._-]{1,128}`, senão ausente). `title_normalized` é `title_lookup_form` do título limpo (`crates/scryer-domain/src/title_spelling.rs:380`). Todos esses campos já passaram pelo saneamento da [seção 10](#10-segredos-e-rede).

- Resolução, codec, áudio, grupo, `tvg-name` e título bruto **não** entram na chave. Entradas que diferem só neles são duplicatas, distinguidas por `duplicate_ordinal` (1, 2, … na ordem do arquivo; acima de 64 → `CATALOG_SOURCE_ENTRY_DUPLICATE_LIMIT`).
- **A identidade é fraca.** Dois homônimos sem ano e sem `tvg-id` têm a mesma chave. Um item retitulado pelo provedor ganha outra. Uma decisão vale para toda entrada com a mesma chave, em qualquer snapshot. A tela mostra o título da entrada ao lado de `offer_title`.
- Nada se herda pela ordem: a decisão não usa `duplicate_ordinal`, e a comparação é refeita por inteiro.
- Canal ao vivo, HLS e DASH são rejeitados. Título com intervalo de episódios entra como `unknown`.
- **`key_fingerprint`** é a igualdade de chaves e multiplicidades: hash dos pares `(offer_key, duplicate_ordinal)` em ordem binária. Duas listas com 720p e 2160p na mesma chave têm o mesmo valor. Hoje ele só é exibido. Se um dia decidir pular a regravação, terá de incluir os campos textuais saneados que a comparação usa (resolução, codec, áudio).

## 12. Comparação

Função pura `compare(offer, local_facts, decision, policy) -> MatchOutcome`, no modelo de `evaluate` de Lists (`crates/scryer-application/src/lists/evaluate.rs:64`). Política atual `catalog-compare-v3` (a `v2` mudou a seleção de candidatos e a fila; a `v3` acrescentou a numeração de lançamento).

| Veredito | Quando |
| --- | --- |
| `owned` | alvo único, e o catálogo local tem **agora** arquivo vinculado ao alvo, sem resolução maior na oferta |
| `version_differs` | como `owned`, mas a classe de resolução da oferta é maior que a maior **classe** entre os arquivos vinculados, calculada por largura ou altura como o upstream ([seção 6](#6-índices-e-a-consulta-que-cada-um-serve)); um arquivo 1920x800 é 1080p. Sem classe de um dos lados, `owned` |
| `missing` | alvo único, e o catálogo local não tem agora arquivo vinculado (filme: nenhuma linha em `media_files` com o `title_id`; episódio: nenhuma em `file_episode_map` com o `episode_id`) |
| `not_in_catalog` | nenhum título local com a forma de busca nem, em oferta de filme, com o IMDb do `tvg-id` (não se aplica a `kind = 'unknown'`), ou decisão `reject` |
| `not_in_catalog` | também quando há títulos sob a chave e nenhum candidato pontua (não se aplica a `kind = 'unknown'`) |
| `uncertain` | qualquer outro caso: vários candidatos, confiança baixa, episódio que não existe no catálogo local, `kind = 'unknown'`, alvo removido, posse que não pode ser afirmada |

**Título da faceta Anime** (desvio aprovado na `PSC-25b2a`, emenda 3.6): o upstream não guarda o tipo do próprio título (`titles` não tem campo de tipo, e um ID TMDB ou IMDb de kind `movie` também aparece em série, como ID de filme mapeado). O coletor lê o título Anime pelo que ele guarda, nesta ordem: com episódio, ou com ID TMDB, IMDb ou TVDB de kind `series` ou `tv`, é série; senão, com ID desses de kind `movie`, é filme, com a posse real de filme e o IMDb de qualquer kind como seu; sem nada disso, é filme com posse `Unknown`, e nunca vira `missing`.

**`missing` significa só "o catálogo local não tem arquivo vinculado agora".** Não é inferido de varredura, de root nem de disco. Se o fato não pode ser afirmado, o veredito é `uncertain` com `CATALOG_SOURCE_COMPARE_POSSESSION_UNKNOWN`, com o alvo. Os fatos locais são coletados ao longo da rodada, lote a lote.

**Confiança** (inteiro de 0 a 100):

| Evidência | Filme | Episódio |
| --- | --- | --- |
| IMDb do `tvg-id` igual | 100 | — |
| forma de busca igual e ano igual | 95 | — |
| forma de busca igual, ano ausente em pelo menos um lado | 85 | — |
| forma de busca igual, ano ±1 | 80 | — |
| uma única série (faceta série ou anime) com a forma, e o episódio `(temporada, episódio)` existe | — | 95 |
| uma de duas ou mais séries sobreviventes com a forma, e o episódio existe nela | — | 80 |
| série com a forma, sem o episódio | — | 0 |

Conflito duro descarta o candidato: diferença de ano de 2 ou mais (também em oferta de episódio), tipo incompatível com a oferta ou com a faceta, ou, em oferta de filme, IMDb divergente. **O IMDb não participa de oferta de episódio**: não pontua nem gera conflito, porque o `tvg-id` pode carregar o IMDb da série ou do episódio. Na heurística (sem `accept` nem `reject`), o alvo automático de filme exige 95 ou mais, folga de 5 sobre o segundo e **nenhum outro título local com o IMDb da oferta**, inclusive um descartado por conflito duro; senão, `uncertain` com os candidatos sobreviventes. A ordem é: melhor nota abaixo de 95 (`CATALOG_SOURCE_COMPARE_LOW_CONFIDENCE`, mesmo empatada); folga menor que 5 (`CATALOG_SOURCE_COMPARE_AMBIGUOUS`, inclusive dois filmes com o IMDb da oferta empatados em 100); IMDb da oferta em outro título (`_LOW_CONFIDENCE`). A unicidade da série é contada entre as séries que **sobrevivem aos conflitos duros** (emenda 3.4, D6): o ano desambigua séries homônimas como desambigua filmes, por exemplo um remake com o mesmo nome, e uma série descartada pelo ano não torna a outra ambígua. Com duas ou mais sobreviventes, o episódio é `uncertain` com `CATALOG_SOURCE_COMPARE_AMBIGUOUS`, confiança 80 quando alguma delas tem o episódio e 0 quando nenhuma tem. Com **6 ou mais** títulos distintos sob a forma (somando as três facetas, de qualquer tipo) ou, em oferta de filme, com o IMDb da oferta, contados pelo coletor, e ao menos um candidato avaliado que pontue (sem conflito duro), o veredito é `uncertain` (`CATALOG_SOURCE_COMPARE_TOO_MANY_CANDIDATES`), com confiança 0 e até 5 candidatos para o operador escolher; sem nenhum candidato pontuado, é `not_in_catalog` (a busca por IMDb continua cortada por `title_id`). Um título Anime sem tipo conhecido não conflita com oferta de episódio. Oferta de episódio sem o par escrito no catálogo usa a ponte TMDB admitida pelo título ([seção 6](#6-índices-e-a-consulta-que-cada-um-serve)), se ela apontar um único episódio. Na heurística, `kind = 'unknown'` é sempre `uncertain` e guarda os candidatos; `accept` e `reject` seguem a decisão. `candidates_json` guarda até 5 candidatos, ordenados por score e depois por `title_id`, cada um com um código de evidência (`CATALOG_SOURCE_EVIDENCE_*`, [seção 14](#14-invariantes)). `target_facet` guarda a faceta do título alvo. Custo por lote de 1 000 ofertas: até 12 leituras base em lote ao upstream, contando as duas da ponte, numa transação de leitura ([seção 6](#6-índices-e-a-consulta-que-cada-um-serve)); chaves saturadas e listas acima do limite de binds acrescentam leituras. A isso se soma 1 transação de escrita, sem consulta por oferta.

## 13. Limites

- **Fontes:** 100 por instância, contando as arquivadas (`CATALOG_SOURCE_LIMIT_REACHED`). O teto é uma guarda aproximada sob concorrência: a contagem e o `INSERT` não compartilham trava, então criações simultâneas podem passar dele por poucas unidades.
- **Entradas:** 500 000 por snapshot (`CATALOG_SOURCE_TOO_MANY_ENTRIES`); 1 024 credenciais distintas por sincronização (`_TOO_MANY_CREDENTIALS`). Linha de até 64 KiB (`_LINE_TOO_LONG`).
- **Tamanho:** URL com até 512 MiB lidos em pedaços, contados na leitura (`_BODY_TOO_LARGE`). Upload pelo escalar próprio `CatalogListUpload`, com até 64 MiB (`MAX_UPLOAD_BYTES`), recusado pelo serviço de sincronização antes de reivindicar o snapshot (`_BODY_TOO_LARGE`, emenda 3.10); o arquivo já recebido é lido em pedaços de 64 KiB, sem segunda cópia, e seus bytes ficam retidos até o fim da sincronização, até 64 MiB por fonte em sincronização.
- **Memória:** contador de duplicatas, pares do fingerprint e até 1 024 credenciais, cerca de 40 MB no teto **[I]**, medido na `PSC-30`.
- **Lotes:** 1 000 na montagem e na comparação, 5 000 na poda, 100 snapshots por passagem de retenção.
- **Download:** 50 ofertas por chamada, 50 episódios por alvo, 1 a 50 conexões por fonte.
- **Job:** `JobKey::CatalogSourceSync`, intervalo padrão de 15 min, ajustável de 5 a 60 (`maintenance.catalog_source_sync_interval_minutes`), como `ListSync` (`crates/scryer-application/src/jobs/definitions.rs:469`, `:497`). Ordem: recuperação (se pendente) → sincronizar até 5 fontes vencidas → assentar mudanças de numeração → comparar até 50 000 ofertas lidas, cobradas na leitura mesmo quando a coleta ou a validação do lote falha, em rodízio por fonte (a rodada maior continua no tick seguinte; [seção 8](#8-transações), emenda 3.9) → podar até 50 000 ofertas. Um tick sem trabalho não escreve.

## 14. Invariantes

1. No máximo um `active` e um `building` por fonte. Estados só andam assim: `building → active → superseded` e `building → failed`.
2. Todo leitor de ofertas e comparações lê o estado do snapshot `active` e as linhas na mesma instrução.
3. A comparação de uma oferta pertence ao mesmo snapshot da oferta (FK composta) e carrega a rodada que a gravou.
4. Contagens de veredito só valem com `comparison_status = 'complete'`.
5. Uma decisão por `(source_id, offer_key)`, nunca apagada pela poda, por snapshot ou por arquivamento.
6. Fonte arquivada: `enabled = 0`, `next_sync_at` nulo, sem `active` nem `building`.
7. Camada de escrita: domínio comum da [seção 3](#3-tabelas); `origin = 'url'` exige `url_encrypted`; `decision = 'accept'` exige `target_title_id`; `reject` e `ignore` exigem alvo nulo. Testes de store provam cada uma nos dois motores (`PSC-25`).
8. Nenhuma coluna guarda URL de oferta ou derivado dela, nem texto de erro de terceiro, salvo o tipo da oferta, pela exceção estreita da [seção 10](#10-segredos-e-rede)(a) (emenda 3.11).
9. No máximo um pedido de download aberto por `(source_id, offer_key_version, offer_key, target_title_id, target_scope_key)`.

**Códigos** (módulo `catalog_sources/refusal.rs`, no formato de `crates/scryer-application/src/lists/refusal.rs`, via `AppError::validation_refused`):
- **Fonte:** `CATALOG_SOURCE_NAME_REQUIRED`, `_NAME_INVALID` (mais de 120 caracteres ou caractere de controle), `_NAME_TAKEN`, `_NAME_CONTAINS_SECRET`, `_LIMIT_REACHED`, `_URL_REQUIRED`, `_URL_INVALID`, `_URL_SCHEME_UNSUPPORTED`, `_URL_EMBEDDED_CREDENTIALS`, `_INTERVAL_INVALID`, `_ARCHIVED`, `_ENCRYPTION_KEY_UNAVAILABLE`, `_URL_UNREADABLE`, `_EDIT_CONFLICT`, `_NOT_FOUND`, `_UPLOAD_HAS_NO_URL`.
- **Rede e leitura:** `_DESTINATION_PRIVATE`, `_DESTINATION_BLOCKED`, `_DESTINATION_UNRESOLVED`, `_REDIRECT_INVALID`, `_REDIRECT_LIMIT_EXCEEDED`, `_FETCH_FAILED` (status como fato), `_FETCH_TIMEOUT`, `_BODY_TOO_LARGE`.
- **Conteúdo:** `_NOT_M3U`, `_HLS_MANIFEST`, `_LINE_TOO_LONG`, `_TOO_MANY_ENTRIES`, `_TOO_MANY_CREDENTIALS`, `_TRUNCATED`, `_EMPTY`, `_MASS_WITHDRAWAL`.
- **Sincronização, consulta e decisão:** `_RECOVERY_PENDING`, `_SYNC_IN_PROGRESS`, `_SYNC_SUPERSEDED`, `_SYNC_INTERRUPTED`, `_PAGE_CURSOR_INVALID`, `_PAGE_CURSOR_STALE`, `_DECISION_TARGET_INVALID`, `_DECISION_OFFER_NOT_ACTIVE`, `_SYNC_ABORTED`; e `CATALOG_COMPARISON_CURSOR_STALE`. Na fronteira do serviço de comparação (emenda 3.9): `CATALOG_SOURCE_ID_INVALID` (id fora do domínio comum), `_OFFER_KEY_INVALID` e `_PAGE_LIMIT_INVALID` (tamanho de página fora do intervalo, com o máximo como fato). Na fronteira do serviço de fontes e na API GraphQL (emenda 3.10): os mesmos `_ID_INVALID`, `_PAGE_LIMIT_INVALID` e `_PAGE_CURSOR_INVALID`, `_UPLOAD_INVALID` (valor que não nomeia um arquivo da requisição multipart) e `_UPLOAD_ORIGIN_URL` (upload para fonte de URL, que só sincroniza pela URL).
- **Download de oferta:** `CATALOG_SOURCE_OFFER_URL_MISSING`, `_OFFER_URL_AMBIGUOUS`, `_OFFER_FILENAME_INVALID` e `_ACQUISITION_` + `CONNECTIONS_INVALID`, `UPLOAD_UNAVAILABLE`, `OFFER_LIMIT`, `EPISODE_LIMIT`, `DISABLED`, `WITHDRAWN`, `TARGET_DIVERGENT`, `TARGET_REQUIRED`, `TARGET_INVALID`, `KIND_UNSUPPORTED`, `TARGET_BUSY`.
- **Falha da rodada de comparação** (`comparison_failure_reason`, [seção 8](#8-transações), passo 5): `CATALOG_COMPARISON_LOCAL_READ_FAILED`, `_LOCAL_FACTS_INCONSISTENT`, `_BATCH_TOO_LARGE`, `_DECISION_INVALID` e `_ROW_INVALID` (emenda 3.9).
- **Contagens de `rejections_json`:** `CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`, `_TITLE_MISSING`, `_FIELD_TOO_LONG`, `_DIRECTIVE_MALFORMED`, `_SECRET_IN_METADATA`, `_DUPLICATE_LIMIT`.
- **Motivos de comparação** (`reason_code`, até 48 caracteres ASCII): `CATALOG_SOURCE_COMPARE_AMBIGUOUS`, `_LOW_CONFIDENCE`, `_TOO_MANY_CANDIDATES`, `_EPISODE_UNKNOWN`, `_KIND_UNKNOWN`, `_TARGET_REMOVED`, `_POSSESSION_UNKNOWN` (emenda 3.4).
- **Evidência dos candidatos** (`candidates_json.reason`, até 48 caracteres ASCII; emenda 3.4): `CATALOG_SOURCE_EVIDENCE_IMDB`, `_TITLE_YEAR`, `_TITLE_YEAR_MISSING`, `_TITLE_YEAR_ADJACENT`, `_SERIES_EPISODE`, `_SERIES_WITHOUT_EPISODE`.

**Eventos:** `CatalogSourceChanged`, `CatalogSourceSnapshotActivated`, `CatalogSourceSyncFailed`, `CatalogSourceComparisonCompleted` e `CatalogSourceDecisionChanged`. O payload leva só IDs, geração, contagens e códigos.

**Permissões:** todas as queries e `sync`, `upload`, `decide`, `clearDecision` e `recompute` pedem `require_app_permission(ManageCatalogSettings)` (`crates/scryer-interface-core/src/lib.rs:1334`). `downloadCatalogOffers` pede a mesma permissão, sem step-up. `create`, `update`, `archive`, `unarchive` e `configureCatalogSourceAcquisition` pedem `require_config_app_permission`, com step-up (`:1346`).

## 15. Adiado

Uma linha por item; nenhum tem desenho no P0.
- Lease, token de posse e takeover entre processos.
- Histórico de presença de ofertas (vigência, retirada, volta, reidentificação).
- Variantes como tabela própria.
- Comparação incremental por oferta e reação a mudanças de arquivo ou título (a de numeração existe, [seção 8](#8-transações)).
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

**Decisões do dono** (todas pendentes; o texto é o padrão provisório):
- **D1 — Retenção.** Depois da poda, só o snapshot ativo tem ofertas e comparações; durante a montagem e a drenagem também existem as do `building` e as dos terminais ainda não podados. Guardam-se os resumos dos 30 snapshots mais recentes por fonte, como teto de convergência.
- **D2 — Decisões.** Uma por `(fonte, offer_key)`, substituída por upsert, sem histórico no P0; arquivar a fonte as preserva.
- **D4 — Identidade.** Chave textual fraca (`key_version` 1), compartilhada por homônimos sem ano nem `tvg-id`.
- **D6 — Comparação (emenda 3.4).** Teto de 6 por forma e por IMDb (a regra de candidatos vazios é histórica; vale a [seção 12](#12-comparação)), chaves de IMDb com e sem prefixo, IMDb fora de oferta de episódio, IMDb contraditório bloqueando o alvo automático, 80 para série não única, aceite que segue o tipo do título alvo, posse desconhecida com código e resolução por classe ([seção 12](#12-comparação)).
- **D5 — Segredos.** Garantia delimitada da [seção 10](#10-segredos-e-rede), com as exclusões declaradas. O teto de 1 024 credenciais distintas faz a sincronização falhar (`CATALOG_SOURCE_TOO_MANY_CREDENTIALS`); nada é descartado em silêncio. O aceite de zero ocorrências da `PSC-30` vale para os casos cobertos.

**Segunda revisão (A–H):** resolvida pelo corte da versão 3 (commit `c36448e3c`): sem lease, vigência, fila, plano persistido, expurgo nem itens de revisão com estados; ausência só como "sem arquivo vinculado"; nada da URL de oferta persistido.

**Terceira revisão — bloqueantes:**
- **B1:** resolvido pelo domínio comum na fronteira de escrita e no restore, por `CHECK` de NUL no SQLite e por equivalência declarada sobre o domínio validado ([seção 3](#3-tabelas)).
- **B2:** resolvido: candidatos só com `title_id`, score e motivo; teto calculado em 761 bytes e `CHECK` em 768; nenhum nome guardado.
- **B3:** resolvido por `comparison_run` em cada linha, página numa instrução com o estado (inclusive vazia), cursor com `snapshot_id` e `comparison_run` e `CATALOG_COMPARISON_CURSOR_STALE`.
- **B4:** resolvido por `comparison_cursor NOT NULL DEFAULT 0`, ordinais a partir de 1 e CAS em `(running, run, cursor)` no lote, no fim e na falha.
- **B5:** resolvido por simplificação: decidir e desfazer só gravam a decisão e `pending`, que é o sinal do debounce; a fila usa anti-join; o plano e as contagens só valem com `complete`, lidos na mesma instrução que a página.
- **B6:** resolvido por `target_facet` na comparação e filtro em SQL na leitura do plano, com custo declarado.
- **B7:** resolvido por saneamento antes do bind, sem reverificação, com garantia delimitada e exclusões declaradas (D5).

**Terceira revisão — importantes:**
- **I1:** o terminal de falha só grava fonte, agenda e evento se o seu CAS afetou 1 linha, e não toca a agenda de fonte arquivada, desabilitada ou com `url_revision` diferente.
- **I2:** um executor de comparação por fonte (trava em processo) mais o CAS do B4; a falha usa o mesmo CAS; uma rodada em `running` continua do cursor gravado no tick seguinte, e só a rodada nova e a recuperação recomeçam do zero.
- **I3:** recuperação obrigatória e retentável (`CATALOG_SOURCE_RECOVERY_PENDING`); a ativação lista as contagens gravadas no snapshot e na fonte.
- **I4:** referências corrigidas (`idx_media_files_title_path_size`, `LOWER(external_id)`, episódio como filtro residual, `DISTINCT` antes do corte); contagens somadas por lote; planos verificados nos dois motores na `PSC-25` e na `PSC-30`.
- **I5:** poda em rodízio por fonte, com orçamento por tick e marca de purga também para snapshot sem ofertas.
- **I6:** `key_fingerprint` é igualdade de chaves e multiplicidades e não decide nada.
- **I7:** teto de fontes declarado como guarda aproximada; decisão em chave sem oferta ativa ou em fonte arquivada é recusada com código.

**Rechecagem da 3.1 (versão 3.2):** controle é C0, DEL e C1; resolução, codec e áudio são canônicos e restritos no DDL; codec de `candidates_json` fixo e validado no restore; contagens na mesma instrução que a página; debounce pelo sinal `pending`; rodada em `running` continua entre ticks; teto de credenciais falha com código; plano vazio fora de `complete`.

**Versão 3.12 (2026-12-26), alinhamento ao código:** identificação assistida (`PSC-90`, só armazenamento); comparação `v2` e `v3` e fila só com candidatos (`PSC-79`, `PSC-80`, `PSC-77`), o que substitui o "candidatos vazios" da saturação em D6 e na emenda 3.4; download de ofertas (`PSC-101`); recálculo por numeração (`PSC-107`); união de episódios (`PSC-109`); regra única de destino público (`PSC-57`); intervalo do job configurável (`PSC-99`).

**Emenda 3.11 (`PSC-28b`), API GraphQL de comparação, revisão, decisões e plano:** `catalogReviewQueue`, `catalogComparisonPage` (por veredito) e `catalogAcquisitionPlan` devolvem o estado da comparação do snapshot ativo lido na mesma instrução que a página ([seção 7](#7-leitura-consistente)): snapshot, status, rodada, conclusão, motivo de falha como código em campo próprio (só com `failed`; o motivo guardado de uma comparação reaberta não sai) e contagens só com `complete` ([seção 14](#14-invariantes), invariante 4); cada item traz os campos textuais da oferta, o tipo, o veredito, o motivo, a confiança, o alvo com a faceta, os candidatos `{titleId, reason, score}` e a decisão que a rodada aplicou (`appliedDecision`; a decisão atual aparece na fila pelo anti-join e em `catalogOfferDecisions`); a página leva `partial` e o aviso `COMPARISON_INCOMPLETE` como enum. Para isso a leitura de página traz também `comparison_failure_reason` do snapshot e `kind` da oferta, colunas das linhas que ela já lia, sem índice novo. Os cursores de página são opacos ao cliente (base64 URL-safe da rodada, dos ids e da chave de ordenação, ou da fonte, da chave e da hora da decisão); um `sourceId` malformado é `CATALOG_SOURCE_ID_INVALID` antes de o cursor ser lido; um cursor que não decodifica é `CATALOG_SOURCE_PAGE_CURSOR_INVALID`, e o de comparação de outra rodada, snapshot ou fonte continua `CATALOG_COMPARISON_CURSOR_STALE`. O cursor de decisões leva a fonte, e o de outra fonte é `CATALOG_SOURCE_PAGE_CURSOR_INVALID`: a lista de decisões não tem rodada nem snapshot para envelhecer, e o cursor alheio só reposicionaria a página, sem ler linhas de outra fonte. `decideCatalogOffer`, `clearCatalogOfferDecision` e `recomputeCatalogComparison` pedem só `ManageCatalogSettings`, sem step-up; as recusas saem com o código do serviço, e os resultados que não são recusa saem como enum (`CLEARED` ou `NO_DECISION`; `REQUESTED` ou `NO_ACTIVE_SNAPSHOT`). O plano lê `disabled_facets()` uma vez por requisição, depois de validar id, limite e cursor. Os resolvedores fazem só o trabalho pedido: sem `candidates` na seleção, a leitura de página não traz nem decodifica `candidates_json`, e sem `items` nenhuma linha vira payload, e a lista de decisões seleciona só a chave e a hora e as decodifica só para a última linha da página; a instrução única de estado e linhas da [seção 7](#7-leitura-consistente) continua, porque o cursor vem da última linha. **Facetas:** a fila de revisão e a lista por veredito não filtram facetas desativadas, porque são fatos sobre a lista da fonte comparada com o acervo, e um filtro pela faceta do alvo nem alcançaria a maior parte da fila, cujas linhas `uncertain` não têm alvo; só o plano, que é a escolha do que adquirir, filtra ([seção 9](#9-plano-de-aquisição-em-dry-run); "Hide choices, not facts" do `AGENTS.md`). A ocultação por usuário fica na web. Decidir não cria título nem age sobre o alvo, então não passa por `ensure_facet_enabled`. Correções de redação da 3.9: o orçamento é cobrado na leitura do lote, também quando a coleta ou a validação falha, e a passagem à fonte seguinte depois de um erro depende de caber um lote no saldo ([seções 8](#8-transações) e [13](#13-limites)); a medição do custo O(D) da fila segue pendente na `PSC-30` ([seção 7](#7-leitura-consistente) e emenda 3.7). **Tipo da oferta (exceção estreita à [seção 10](#10-segredos-e-rede)(a)):** o classificador do parser pode ler, em memória, o prefixo de caminho da forma Xtream e a extensão para decidir entre filme, episódio e desconhecido; só esse enum de três valores é gravado (`kind`), entra na chave da oferta e sai na API, sem host, id, credencial nem texto da URL; da mesma classificação sai só a contagem de canais ao vivo em `rejections_json` (`CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`, um número); e o motivo da classificação (`ClassificationReason`) não sai do parser: não vai a coluna, evento, log nem resposta ([seção 14](#14-invariantes), invariante 8). Nenhuma instância grava dados com o binário do fork, então não há linhas a tratar. **Valores técnicos:** resolução, codec e dicas de áudio são lidos do título, do `tvg-name` e do `group-title`, nessa ordem e com os mesmos limites, e lidos de novo depois do saneamento quando ele anula um campo, para que uma credencial grafada como valor canônico (`hevc`, `1080p`) não volte como atributo técnico ([seção 10](#10-segredos-e-rede)(b)). **Seção 7:** a redação passa a dizer que o anti-join tira a linha decidida da fila na hora, com o custo residual O(D) das linhas ainda marcadas na projeção, e os campos do estado têm os nomes da API.

**Emenda 3.10 (`PSC-28a`), API GraphQL de fontes, sincronização, upload e eventos:** a fonte expõe `hasUrl: Boolean` no lugar de `url: SecretValue { stored }`, e a URL entra como argumento secreto e nunca volta ([seção 10](#10-segredos-e-rede)); `syncCatalogSource` e `uploadCatalogSource` respondem quando o snapshot é reivindicado (`building`, com id e geração), com as recusas da [seção 8](#8-transações) ainda síncronas, e o resto corre em tarefa própria; o serviço de fontes recusa id fora do domínio (`CATALOG_SOURCE_ID_INVALID`), página fora de 1 a 100 (`_PAGE_LIMIT_INVALID`) e cursor impossível (`_PAGE_CURSOR_INVALID`); a lista deixa as arquivadas de fora salvo pedido, filtrando no SQL; o upload usa o escalar próprio `CatalogListUpload` em vez do `Upload` do async-graphql, cujo parse e cuja leitura do arquivo entram em pânico com índice inválido: o escalar aceita qualquer valor e o resolvedor lê o arquivo por índice verificado, e o valor que não nomeia um arquivo da requisição é `CATALOG_SOURCE_UPLOAD_INVALID`; o serviço recusa, antes de reivindicar o snapshot e de ler o arquivo, upload para fonte de URL (`CATALOG_SOURCE_UPLOAD_ORIGIN_URL`) e upload acima de 64 MiB (`_BODY_TOO_LARGE`, [seção 13](#13-limites)), depois das recusas de id, recuperação pendente, sincronização em curso, fonte ausente e arquivada, na ordem da [seção 8](#8-transações); a tarefa que espera o fim de uma sincronização aceita registra em `warn` só ids, geração e código quando ela para com erro, e uma aceitação cancelada pelo desligamento do processo fica em `building` até a recuperação da partida seguinte, que a falha como `CATALOG_SOURCE_SYNC_INTERRUPTED` (sem drenagem no desligamento); sincronização de operador pulada (`SyncStart::Skipped`, que só o agendador produz com fonte desativada) é erro interno, guarda que nenhum cliente alcança; os cinco eventos da área entram no stream de domínio como projeção operacional, visíveis a quem gerencia catálogo no feed, no histórico e no log de auditoria (que pede também a permissão de sistema), com payload só de ids, gerações, contagens e códigos ([seção 14](#14-invariantes)); o erro de sintaxe de uma operação GraphQL malformada, que repete a linha da operação e com ela uma URL de fonte, volta só a quem enviou a requisição e não entra em log ([seção 10](#10-segredos-e-rede)).

**Emenda 3.9 (`PSC-25b3b`), fase de comparar do job:** rodízio que guarda onde retomar, **na** fonte que o orçamento não alcançou ou **depois** da que o esgotou, para que uma fonte que volta a `pending` a cada tick e quase enche o orçamento não deixe a seguinte sem turno; orçamento de 50 000 cobrado das ofertas lidas, comparadas ou não, com o lote gravado ou não, separado da contagem de linhas gravadas do relatório; sem orçamento para outro lote, a checagem de fim do store fecha a rodada que terminou no múltiplo exato, sem ler um lote a mais; trava de comparação separada da sincronização, sem espera e sem escrita quando ocupada; falha da rodada pelo tipo do erro, com `CATALOG_COMPARISON_ROW_INVALID` para linha fora do domínio; e, na fronteira do serviço, `CATALOG_SOURCE_ID_INVALID`, `_OFFER_KEY_INVALID` e `_PAGE_LIMIT_INVALID` ([seções 8](#8-transações), [13](#13-limites) e [14](#14-invariantes)).

**Emenda 3.8 (`PSC-25b3a`), serviços de fonte e sincronização:** a reivindicação falha, sob a trava e na mesma transação, o `building` órfão da fonte com `CATALOG_SOURCE_SYNC_INTERRUPTED`; desarquivar segue a origem (URL volta habilitada e vencida, upload volta desabilitada e sem agenda); só destino público, pela guarda da área, com cliente direto na rede; o log do transporte fica fora da garantia de segredos ([seções 8](#8-transações) e [10](#10-segredos-e-rede)).

**Emenda 3.7 (`PSC-25b2b`), rodada, decisões e leituras de revisão:** página parcial em qualquer status de comparação; `OFFSET 0` no anti-join da fila no PostgreSQL, com o custo O(D) por página das decisões ainda não cobertas por rodada declarado e a medição pendente na `PSC-30` ([seção 7](#7-leitura-consistente)).

**Emenda 3.6 (`PSC-25b2a`), coletor de fatos locais:** desvios aprovados nas [seções 6](#6-índices-e-a-consulta-que-cada-um-serve) e [12](#12-comparação): busca por `(facet, match_term)` com os termos também numa lista `IN`; chaves pela forma do upstream (`title_match_form`), com a forma sem ano final só casando com `literal_term` igual à forma inteira; filtro `term_kind` das vias exatas; visão consistente das leituras de um lote; e o tipo do título da faceta Anime lido pelo que ele guarda, com posse `Unknown` na falta de evidência.

**Emenda 3.5 (`PSC-25b1`), store, sincronização e poda:** agenda de `next_sync_at` ao criar, habilitar e editar; backoff contado pelas falhas seguidas entre os 6 snapshots anteriores ao que falhou; violação de unicidade no `INSERT` da reivindicação como erro de repositório; lote curto da poda marca `offers_purged_at`; e o resumo de snapshot só é apagado quando não resta oferta dele ([seção 8](#8-transações)).

**Emenda 3.4 (provisória, D6), revisão do comparador da `PSC-26`:** teto de 6 títulos também por IMDb, contado pelo coletor (histórico, substituído na 3.12: `candidates_json` vazio na saturação); forma contada nas três facetas; uma regra de chaves de IMDb para coletor e comparador, sem comparação numérica; IMDb fora de oferta de episódio, com o conflito de ano mantido; IMDb da oferta em outro título bloqueia o alvo automático de filme; série não única pontua 80; aceite com alvo removido mantém confiança 100, e o tipo do título alvo decide o ramo; `_POSSESSION_UNKNOWN` e os códigos `CATALOG_SOURCE_EVIDENCE_*`; `version_differs` por classe de resolução, não por altura; ano ausente "em pelo menos um lado". Ajuste final antes do merge: IMDb local comparado sem `trim`, como a consulta indexada; unicidade da série contada entre as sobreviventes aos conflitos duros; empate por IMDb é `AMBIGUOUS`; custo por lote recontado como inferência.

**Emenda 3.3 (provisória, D5):** credencial só no userinfo, nas duas formas Xtream e em chave de query de lista fechada, contada pela identidade inteira; demais valores de query e fragmento só para a própria entrada, com 8 ou mais caracteres; URLs de guia do cabeçalho junto da URL de configuração; `_NAME_INVALID` listado; `rejections_json` conta campos e `entries_rejected` conta entradas.
