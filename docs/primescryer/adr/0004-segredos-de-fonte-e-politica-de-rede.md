# ADR 0004 — Segredos de fonte e política de rede

- **Estado:** proposta, versão 3.2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-28`, `PSC-30`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 10 e 14.

## Contexto

URLs de fonte e de oferta carregam credencial de várias formas: userinfo, query, segmentos de caminho e tokens opacos. O fork é público, e logs, eventos, erros, diagnósticos e backups circulam. A versão 2 ainda extraía host, extensão, forma e ID de caminho da URL de oferta para a chave e para as evidências, e guardava ETag em claro. A segunda revisão mostrou que um padrão sintático não torna esses dados públicos.

O Scryer já tem cifra obrigatória (`crates/scryer-infrastructure-crypto/src/config.rs:42`), validação de destino público (`crates/scryer-outbound-http/src/lib.rs:1316`) e redirect revalidado (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`). No P0, só rede pública.

## Decisão

1. **Garantia delimitada** **[decisão do dono D5, pendente; esta redação é o padrão provisório]**:
   - (a) nada da URL de oferta é persistido: nem URL, nem host, extensão, ID de caminho, logo, forma ou hash. A URL vive só em memória, num tipo com `Debug` e `Display` redigidos;
   - (b) antes do bind, cada campo de texto da entrada é comparado com os componentes sensíveis da URL da própria entrada, da URL de configuração e de um conjunto em memória das credenciais já vistas na sincronização. Ao atingir 1 024 credenciais distintas, a sincronização falha com `CATALOG_SOURCE_TOO_MANY_CREDENTIALS` e o snapshot em construção vira `failed`; nada é descartado em silêncio. A comparação usa mínimo de 4 caracteres, comparação sem diferenciar maiúsculas e também na forma percent-decodificada. Campo que contém um deles é gravado como `NULL` e contado. Nada é reverificado depois de gravado;
   - (c) o nome da fonte é recusado na criação e na edição se contiver componente sensível da URL de configuração (`CATALOG_SOURCE_NAME_CONTAINS_SECRET`);
   - (d) erro de transporte nunca é formatado nem registrado com a cadeia de causas; vira código e fatos tipados na fronteira.
2. **Fora da garantia:** metadado de uma entrada que repete uma credencial vista pela primeira vez numa entrada posterior; segredo em representação não reconhecível (base64, segmento de caminho genérico, menos de 4 caracteres). Esses casos podem chegar a uma tabela `Export` e ao backup.
3. **URL da fonte cifrada**, com `encrypt_value(…, require_key = true)`. Sem chave, nada é gravado (`CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`). A API expõe só `SecretValue { stored }` e o nome dado pelo operador.
4. **Sem validadores HTTP.** Não há ETag, Last-Modified nem 304, e nada da resposta HTTP é guardado.
5. **Componentes sensíveis** são usuário e senha do userinfo, valores de query, o fragmento e os segmentos de usuário e senha da forma Xtream. Componentes de um `Location` de redirect não entram no conjunto e nunca são registrados.
6. **Rede só pública.** Redirect revalidado a cada salto, no máximo 3, sem cabeçalho de credencial nem cookie. Credencial em userinfo na URL da fonte é recusada (`CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS`).
7. **Permissão por operação.** Leitura, sincronização, upload, decisão e recálculo pedem `require_app_permission(ManageCatalogSettings)`. Criar, alterar, arquivar e desarquivar fonte pedem `require_config_app_permission`, com step-up.

## Alternativas descartadas

- **Redação por lista de nomes** (versão 1). Deixa passar formas desconhecidas.
- **Campos "públicos" extraídos da URL** (versão 2). Um segmento numérico, a extensão ou o host podem carregar segredo ou identificador de conta.
- **Guardar a URL de oferta cifrada.** O dry-run não a usa; o P1 relê a fonte antes de agir.
- **Rede privada no P0.** Abre SSRF para a rede do operador antes de uma revisão de segurança própria.

## Consequências

- `url_redaction.rs` não muda.
- O que fica fora da garantia (decisão 2) é risco residual declarado até o dono decidir D5.
- Restaurar o backup em outra instância exige a mesma chave de cifra.
- A `PSC-30` procura usuário e senha sintéticos em logs, eventos, erros, respostas e colunas e precisa achar zero ocorrências nos casos cobertos pela decisão 1: componentes sensíveis (decisão 5) com 4 ou mais caracteres, crus ou percent-decodificados, em qualquer caixa, vindos da mesma entrada, da URL de configuração ou de entrada anterior. Também prova que uma lista com 1 024 credenciais distintas falha com o código, sem ativar ofertas. Os casos da decisão 2 ficam fora desse aceite.
