# ADR 0001 — Crescer por adição, com a trilha `ps`

- **Estado:** proposta, versão 3.2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-17` (estratégia de migrations), [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 1, 3, 4 e 5.

## Contexto

O PrimeScryer é um fork do Scryer que recebe as versões do upstream. O upstream numera migrations em sequência, guarda o ledger em `_sqlx_migrations` e às vezes reconstrói tabelas: o SQLite não altera `CHECK` nem FK sem `CREATE TABLE … _new`. Um baseline novo do upstream pode reescrever o schema inteiro.

O P0 precisa de 5 tabelas novas: fontes, snapshots, ofertas, comparações e decisões. Nada no P0 exige mudar uma tabela do upstream.

Se as tabelas do fork entrassem na sequência do upstream, cada versão nova traria colisão de número. Se tivessem FK para `titles` ou `episodes`, uma reconstrução dessas tabelas no upstream apagaria em cascata dados do fork. No SQLite, o `sqlx` liga `foreign_keys` por padrão, e o Scryer não desliga (`crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262`). O backup recusa um grafo de FKs com ciclo (`crates/scryer-infrastructure-runtime/src/sqlite_backup.rs:427`).

## Decisão

1. **Só adição.** O P0 não altera colunas, índices nem `CHECK` de tabelas do upstream. Toda tabela nova tem prefixo `ps_`, e todo índice, `ps_idx_`. Índices aditivos `ps_idx_*` sobre tabelas do upstream são permitidos exclusivamente pela lista constante do módulo [`maintenance_indexes`](../../../crates/scryer-infrastructure-datastore/src/maintenance_indexes.rs). A reconciliação roda no boot, após as duas trilhas e fora dos dois ledgers. A trilha `ps_` nunca cria esses índices por migration.
2. **Trilha própria.** As migrations ficam em `crates/scryer/src/db/primescryer/{sqlite,postgres}/NNNN_*.sql` e são aplicadas por `ps_migrations` depois das do upstream. O ledger é `ps_schema_migrations`, com checksum e imutabilidade. A numeração é própria e começa em `0001`.
3. **Sem FK para o upstream.** `target_title_id` e `target_episode_id` são `TEXT` simples. Um alvo que sumiu vira `uncertain` na próxima comparação, e a decisão do operador fica.
4. **FK só entre tabelas `ps_*`, sem ciclo nem autorreferência.** O grafo é snapshots → fontes, ofertas → snapshots, comparações → ofertas e decisões → fontes. Não há ponteiro de snapshot ativo na fonte: o ativo é o snapshot com `status = 'active'`, único por índice parcial.
5. **Sem `CHECK` em enumeração aberta.** `CHECK` só em conjunto fechado (0/1), faixa numérica, tamanho e coerência entre colunas.
6. **Domínio comum nos dois motores.** Na fronteira de escrita e no restore, todo texto é UTF-8 sem NUL nem caractere de controle (C0, DEL e C1), todo inteiro é bind `i64` e as datas são UTC na representação que o upstream já usa. O SQLite repete a proibição de NUL em `CHECK` nas colunas vindas da lista ou do operador. Resolução, codec e áudio são valores canônicos do parser, restritos a `[a-z0-9]` nos dois DDLs. Os dois DDLs são equivalentes sobre esse domínio validado.
7. **A trilha `ps` nunca reconstrói uma tabela-pai `ps_*` sem tratar as filhas antes**, como faz `0348_lifecycle_rules.sql`.
8. **Backup.** As 5 tabelas `ps_catalog_*` são `Export`, e `ps_schema_migrations` é `Ignore`. Não há tabela `ResetOnRestore`. Depois de um restore, a recuperação obrigatória na partida transforma snapshot `building` em `failed` e devolve a comparação `running` a `pending`. Um bundle de antes da trilha `ps` restaura sem erro.
9. **Validação.** Em `ValidateOnly`, falha da trilha usa `DATASTORE_DATABASE_MIGRATION_CHECK_FAILED` (`crates/scryer-infrastructure-datastore/src/error_reasons.rs:4`), com o fato `migration_track = "primescryer"`.

## Alternativas descartadas

- **Migrations do fork na sequência do upstream.** Colidem a cada versão do upstream.
- **FK para `titles`/`episodes` com `CASCADE`.** Uma reconstrução do upstream apagaria comparações e decisões sem aviso.
- **FK para o upstream sem ação.** A exclusão de um título pelo upstream passaria a falhar por causa de uma linha do fork.
- **Ponteiro `active_snapshot_id` com FK** (versão 1). Fecha um ciclo que o backup recusa.
- **Colunas novas em `titles` ou `media_files`.** Cada merge do upstream viraria conflito.

## Consequências

- Merges do upstream não conflitam com o schema do fork, salvo se o upstream criar uma tabela com prefixo `ps_`, o que o teste estático detecta.
- O teste estático da trilha verifica: só `ps_*`, PK com `NOT NULL`, sem ciclo de FK e as mesmas colunas e índices nos dois motores.
- A `PSC-17` parte 2 é dona única de `ps_migrations/`, `db/primescryer/`, das chamadas nos dois `services.rs`, da linha em `datastore/src/lib.rs` e do bloco `ps_*` em `BACKUP_TABLE_CATALOG`.
- Toda migration `ps` nova passa pelo coordenador, uma por vez.
