/*
** SQLCipher can take its cryptography from LibTomCrypt. This header offers the
** few functions it calls there and passes them on to Windows' own library
** (CNG), so that encrypted books need no further dependency.
**
** Only sqlite3.c of libsqlite3-sys includes this file.
*/
#ifndef BALANCE_TOMCRYPT_H
#define BALANCE_TOMCRYPT_H

#include <windows.h>
#include <bcrypt.h>
#include <stdlib.h>
#include <string.h>
#pragma comment(lib, "bcrypt.lib")

#define CRYPT_OK 0
#define CRYPT_ERROR 1
#define SCRYPT "Windows CNG"

/* Random numbers come from the system, so nothing is seeded here. */
typedef struct { int unused; } prng_state;
static const int fortuna_desc = 0;

static int register_prng(const int *prng) { return *prng; }
static int fortuna_start(prng_state *prng) { prng->unused = 0; return CRYPT_OK; }
static int fortuna_ready(prng_state *prng) { return CRYPT_OK; }
static int fortuna_done(prng_state *prng) { return CRYPT_OK; }
static int fortuna_add_entropy(const unsigned char *in, unsigned long size, prng_state *prng) {
  return CRYPT_OK;
}
static unsigned long fortuna_read(unsigned char *out, unsigned long size, prng_state *prng) {
  if (!BCRYPT_SUCCESS(BCryptGenRandom(NULL, out, size, BCRYPT_USE_SYSTEM_PREFERRED_RNG))) {
    /* SQLCipher does not look at the result, and keys must never be guessable. */
    abort();
  }
  return size;
}

/* Hashes and the cipher are known by their place in these lists. */
typedef struct { const char *name; unsigned long hashsize; } balance_hash;
typedef struct { const char *name; int max_key_length; int block_length; } balance_cipher;

static const balance_hash hash_descriptor[] = {
  { "sha1", 20 },
  { "sha256", 32 },
  { "sha512", 64 },
};
static const balance_cipher cipher_descriptor[] = {
  { "rijndael", 32, 16 },
};
#define sha1_desc hash_descriptor[0]
#define sha256_desc hash_descriptor[1]
#define sha512_desc hash_descriptor[2]
#define rijndael_desc cipher_descriptor[0]

static int register_hash(const balance_hash *hash) { return (int)(hash - hash_descriptor); }
static int register_cipher(const balance_cipher *cipher) { return 0; }

static int find_hash(const char *name) {
  int i;
  for (i = 0; i < 3; i++) {
    if (strcmp(hash_descriptor[i].name, name) == 0) return i;
  }
  return -1;
}
static int find_cipher(const char *name) {
  return strcmp(cipher_descriptor[0].name, name) == 0 ? 0 : -1;
}

static BCRYPT_ALG_HANDLE balance_hmac(int hash) {
  switch (hash) {
    case 0: return BCRYPT_HMAC_SHA1_ALG_HANDLE;
    case 1: return BCRYPT_HMAC_SHA256_ALG_HANDLE;
    default: return BCRYPT_HMAC_SHA512_ALG_HANDLE;
  }
}

typedef struct { BCRYPT_HASH_HANDLE handle; unsigned long size; } hmac_state;

static int hmac_init(hmac_state *state, int hash, const unsigned char *key, unsigned long key_size) {
  state->handle = NULL;
  state->size = hash_descriptor[hash].hashsize;
  return BCRYPT_SUCCESS(BCryptCreateHash(balance_hmac(hash), &state->handle, NULL, 0,
                                         (PUCHAR)key, key_size, 0))
             ? CRYPT_OK
             : CRYPT_ERROR;
}
static int hmac_process(hmac_state *state, const unsigned char *in, unsigned long size) {
  if (BCRYPT_SUCCESS(BCryptHashData(state->handle, (PUCHAR)in, size, 0))) return CRYPT_OK;
  BCryptDestroyHash(state->handle);
  return CRYPT_ERROR;
}
static int hmac_done(hmac_state *state, unsigned char *out, unsigned long *size) {
  NTSTATUS status = BCryptFinishHash(state->handle, out, state->size, 0);
  BCryptDestroyHash(state->handle);
  *size = state->size;
  return BCRYPT_SUCCESS(status) ? CRYPT_OK : CRYPT_ERROR;
}

static int pkcs_5_alg2(const unsigned char *password, unsigned long password_size,
                       const unsigned char *salt, unsigned long salt_size, int rounds, int hash,
                       unsigned char *out, unsigned long *size) {
  return BCRYPT_SUCCESS(BCryptDeriveKeyPBKDF2(balance_hmac(hash), (PUCHAR)password, password_size,
                                              (PUCHAR)salt, salt_size, (ULONGLONG)rounds, out,
                                              *size, 0))
             ? CRYPT_OK
             : CRYPT_ERROR;
}

typedef struct { BCRYPT_KEY_HANDLE key; unsigned char iv[16]; } symmetric_CBC;

static int cbc_start(int cipher, const unsigned char *iv, const unsigned char *key, int key_size,
                     int rounds, symmetric_CBC *cbc) {
  cbc->key = NULL;
  memcpy(cbc->iv, iv, sizeof(cbc->iv));
  return BCRYPT_SUCCESS(BCryptGenerateSymmetricKey(BCRYPT_AES_CBC_ALG_HANDLE, &cbc->key, NULL, 0,
                                                   (PUCHAR)key, (ULONG)key_size, 0))
             ? CRYPT_OK
             : CRYPT_ERROR;
}
static int cbc_done(symmetric_CBC *cbc) {
  if (cbc->key != NULL) BCryptDestroyKey(cbc->key);
  SecureZeroMemory(cbc, sizeof(*cbc));
  return CRYPT_OK;
}
static int cbc_encrypt(const unsigned char *in, unsigned char *out, unsigned long size,
                       symmetric_CBC *cbc) {
  ULONG done = 0;
  NTSTATUS status = BCryptEncrypt(cbc->key, (PUCHAR)in, size, NULL, cbc->iv, sizeof(cbc->iv), out,
                                  size, &done, 0);
  if (BCRYPT_SUCCESS(status) && done == size) return CRYPT_OK;
  cbc_done(cbc);
  return CRYPT_ERROR;
}
static int cbc_decrypt(const unsigned char *in, unsigned char *out, unsigned long size,
                       symmetric_CBC *cbc) {
  ULONG done = 0;
  NTSTATUS status = BCryptDecrypt(cbc->key, (PUCHAR)in, size, NULL, cbc->iv, sizeof(cbc->iv), out,
                                  size, &done, 0);
  if (BCRYPT_SUCCESS(status) && done == size) return CRYPT_OK;
  cbc_done(cbc);
  return CRYPT_ERROR;
}

#endif
