# ADR 0002 — Fontes de catálogo, snapshot e chave de oferta

- **Estado:** proposta (`PSC-16`). Aguarda aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-25`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 4, 7, 8 e 9.

## Contexto

Uma fonte M3U VOD pode ter 500 mil entradas. Ela muda sem aviso: itens entram, saem e voltam, títulos são corrigidos e a ordem das linhas muda. Muitas URLs carregam usuário e senha no caminho (`/movie/{usuário}/{senha}/{id}.mp4`) ou na query.

O resto do pipeline (casamento, comparação, revisão, plano) precisa de uma identidade estável por item. Precisa também de um "estado atual" que nunca seja meio velho e meio novo. Uma leitura truncada ou vazia não pode fazer o acervo parecer sem fonte.

O Scryer já tem uma área chamada `source_import` (`JobKey::SourceImport`, `crates/scryer-application/src/jobs/definitions.rs:208`), que importa configuração de outras ferramentas. O nome novo não pode colidir.

## Decisão

1. **Nome da área:** `catalog_sources`. Job `JobKey::CatalogSourceSync`, códigos `CATALOG_SOURCE_*`, eventos `CatalogSource*`, tabelas `ps_catalog_*`.
2. **Snapshot com geração.** Cada leitura que muda algo recebe uma geração por fonte. Ofertas novas e versões novas são gravadas com essa geração enquanto o snapshot está `pending`, e ficam invisíveis porque os leitores filtram pela geração ativa. A troca é uma transação curta que move o ponteiro `active_snapshot_id`/`active_generation` da fonte.
3. **Snapshot falho não muda nada.** Falha, cancelamento ou reinício marcam o snapshot `failed`; as linhas da geração são desfeitas por dois comandos indexados e idempotentes. `pending` nunca é promovido depois de reinício.
4. **Proteções.** Snapshot sem entradas aceitas não ativa (`CATALOG_SOURCE_EMPTY`). Snapshot que retiraria mais de 50% das ofertas só ativa com `allowMassWithdrawal` (`CATALOG_SOURCE_MASS_WITHDRAWAL`). Retirar oferta nunca apaga título nem arquivo.
5. **Leitura igual não escreve.** GET condicional (ETag, Last-Modified). Sem delta, nenhuma linha de snapshot nem evento; só `last_checked_at` e `next_sync_at`.
6. **Oferta separada da observação.** `ps_catalog_offers` guarda identidade, presença e casamento. `ps_catalog_offer_versions` guarda o que a fonte disse em cada geração (`valid_from_generation`, `valid_to_generation`). Evidência antiga não é sobrescrita.
7. **Chave de oferta** **[decisão do dono]**. BLAKE3 com `HashDomain::CatalogSourceOfferKey`, sobre a primeira regra que se aplica:
   1. `provider_item`: id do item na forma Xtream da URL, com os segmentos de usuário e senha descartados;
   2. `tvg_id`: atributo `tvg-id` não vazio e único no snapshot;
   3. `normalized`: tipo, forma de busca do título, ano, temporada, episódio e variante;
   4. `normalized_ordinal`: colisão de (3), com ordinal.
   O esquema fica gravado em `key_scheme`.
8. **Fingerprint de conteúdo** sobre campos normalizados, URL redigida e `url_revision` da fonte. A URL com credencial nunca entra em hash.
9. **Canal ao vivo** é contado como rejeição (`CATALOG_SOURCE_ENTRY_LIVE_CHANNEL`) e não vira oferta.
10. **Adaptador.** Porta `CatalogSourceAdapter` que devolve lotes de `CatalogEntry` neutro de formato. O M3U é o P0; o Xtream (`player_api`) do P1 implementa a mesma porta e gera as mesmas chaves `provider_item`.

## Alternativas descartadas

- **Hash da URL como chave.** A URL tem credencial e muda quando o usuário troca a senha; todas as ofertas mudariam de identidade.
- **Posição da linha na lista como chave.** Qualquer inserção no meio renumera o resto.
- **Apagar e recriar a lista a cada sincronização.** Escrita proporcional ao tamanho da lista, perde decisões de revisão e quebra a regra de que loop ocioso não escreve.
- **Tabela de "membros do snapshot" com uma linha por oferta por geração.** 500 mil linhas por leitura, mesmo sem mudança.
- **Ativar com o que deu para ler.** Uma lista truncada faria metade do acervo parecer sem fonte.

## Consequências

- O custo de escrita de uma sincronização é proporcional ao delta.
- Retiradas exigem um conjunto de chaves em memória (cerca de 12 MB para 500 mil entradas; teto de 1 milhão).
- Chaves `normalized_ordinal` são instáveis. A tela mostra o esquema da chave para o operador entender por que uma decisão de revisão não se manteve.
- Mudar a hierarquia da chave depois que existem ofertas troca a identidade de todas. Isso exigiria migração de chave, com nova ADR.
