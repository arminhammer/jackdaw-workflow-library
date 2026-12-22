COPY (SELECT @N@ AS n) TO 'answer.parquet' (FORMAT parquet)
