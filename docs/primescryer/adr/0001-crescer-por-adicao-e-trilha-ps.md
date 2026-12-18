# ADR 0001 — Crescer por adição, com a trilha `ps`

- **Estado:** proposta, versão 2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-17` (estratégia de migrations), [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 3, 4 e 21.

## Contexto

O PrimeScryer é um fork do Scryer que recebe as versões do upstream. O upstream numera migrations em sequência, guarda o ledger em `_sqlx_migrations` e às vezes reconstrói tabelas (SQLite não altera `CHECK` nem FK sem `CREATE TABLE … _new`). Um baseline novo do upstream pode reescrever o schema inteiro.

O P0 precisa de 11 tabelas novas para fontes de catálogo, snapshots, ofertas, casamento, comparação, revisão e plano em dry-run. Nada no corte do P0 exige mudar uma tabela do upstream.

Se as tabelas do fork entrassem na sequência do upstream, cada versão nova do upstream traria colisão de número. Se tivessem FK para `titles` ou `episodes`, uma reconstrução dessas tabelas no upstream apagaria em cascata dados do fork que o upstream não conhece. No SQLite, o `sqlx` liga `foreign_keys` por padrão, e o Scryer não desliga (`crates/scryer-infrastructure-datastore/src/sqlite/services.rs:242-262`).

O backup exporta as tabelas em ordem de dependência e recusa um grafo de FKs com ciclo (`crates/scryer-infrastructure-runtime/src/sqlite_backup.rs:427`). A versão 1 do modelo tinha um ciclo entre a fonte e o snapshot ativo; a `PSC-17` parte 2 o encontrou.

## Decisão

1. **Só adição.** O P0 não altera colunas, índices nem `CHECK` de tabelas do upstream. Toda tabela nova tem prefixo `ps_`; todo índice, `ps_idx_`.
2. **Trilha própria.** Migrations em `crates/scryer/src/db/primescryer/{sqlite,postgres}/NNNN_*.sql`, aplicadas por `ps_migrations` (`crates/scryer-infrastructure-datastore/src/ps_migrations/`) depois das migrations do upstream, com ledger `ps_schema_migrations` (checksum, imutabilidade). Numeração própria, começando em `0001`.
3. **Sem FK para o upstream** **[decisão do dono D1]**. Colunas como `title_id`, `unit_id` e `library_id` são `TEXT` simples, como `media_issues.title_id` no upstream. A consistência vem do consumidor de eventos, de varreduras limitadas (órfãos e convergência) e de leitores que tratam alvo ausente.
4. **FK só entre tabelas `ps_*`**, com `ON DELETE CASCADE` ou `SET NULL`.
5. **Nenhum ciclo de FK entre tabelas exportadas**, nem autorreferência por FK. Um ponteiro que fecharia ciclo (como o do snapshot ativo) fica sem FK e é protegido por `CHECK`, índice único parcial e pelo protocolo de escrita.
6. **Sem `CHECK` em enumeração aberta.** Valores de estado são validados na aplicação. `CHECK` só em conjunto fechado (0/1, faixa de score, soma de contagens).
7. **A trilha `ps` nunca reconstrói uma tabela-pai `ps_*` sem tratar as filhas antes** (copiar e restaurar, ou apagar e recriar na ordem certa, como faz `0348_lifecycle_rules.sql`).
8. **Backup.** As tabelas de dados `ps_catalog_*` são `Export`; `ps_catalog_job_state` (cursores e estado de roots) é `ResetOnRestore`; `ps_schema_migrations` é `Ignore`. Um bundle tirado antes da trilha `ps` restaura sem erro.
9. **Validação.** Em `ValidateOnly`, falha da trilha usa o código existente `DATASTORE_DATABASE_MIGRATION_CHECK_FAILED`, com o fato `migration_track = "primescryer"`.

## Alternativas descartadas

- **Migrations do fork na sequência do upstream.** Colide a cada versão do upstream e exige renumerar.
- **FK para `titles`/`episodes` com `ON DELETE CASCADE`.** Uma reconstrução do upstream apagaria ofertas casadas, vereditos e decisões de revisão sem aviso.
- **FK para o upstream sem ação.** A exclusão de um título pelo upstream passaria a falhar por causa de uma linha do fork.
- **Colunas novas em `titles` ou `media_files`.** Cada merge do upstream que mexesse nessas tabelas viraria conflito no schema e no código de mapeamento.
- **Banco separado para o fork.** Perde a transação única com os eventos de domínio e duplica backup e configuração.

## Consequências

- Merges do upstream não conflitam com o schema do fork, salvo se o upstream criar uma tabela com prefixo `ps_` (o teste estático da trilha detecta).
- Uma linha `ps_*` pode apontar para um título já apagado por alguns instantes. Leitores tratam o id ausente como "alvo indisponível", e o job limpa por evento ou varredura.
- O teste estático da trilha também verifica que o grafo de FKs das tabelas `ps_*` não tem ciclo.
- A `PSC-17` parte 2 é dona única de `ps_migrations/`, de `db/primescryer/`, das chamadas em `sqlite/services.rs` e `postgres/services.rs`, da linha em `datastore/src/lib.rs` e do bloco `ps_*` em `BACKUP_TABLE_CATALOG`.
- Toda migration `ps` nova passa pelo coordenador, uma por vez, para não haver dois números iguais em branches paralelas.
