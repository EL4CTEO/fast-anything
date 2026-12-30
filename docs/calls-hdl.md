# Replay a Verilog or VHDL simulation

[The paired example](../examples/v4-hdl) runs the same six input vectors through a SystemVerilog adder and a VHDL adder. Each returns a nine-bit sum of two unsigned bytes. The example uses a trusted `fast-replay.json` driver and runs entirely in software.

Run the commands below from the example directory using a local Fast Anything build. Choose either simulator. The SystemVerilog example requires `iverilog` and `vvp` on PATH.

```sh
node check.mjs sv
fast scan --calls --focus adder.sv::add_bytes -- node check.mjs sv
```

The VHDL example requires `ghdl` on PATH.

```sh
node check.mjs vhd
fast scan --calls --focus adder.vhd::add_bytes -- node check.mjs vhd
```

Both workloads print `Carry-outs 3`. Each simulator compiles its design and testbench in a temporary directory. The shared driver validates the byte pairs and writes the same decimal input format for each bench. The bench emits one sum per row. The configuration disables generated inputs to keep the six vectors identical across languages. Verification repeats them in reverse order.

The [integration test](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-hdl.test.mjs) edits a trial copy to cap the result at 509. Only `255 + 255` changes, from 510 to 509. The number of carry-outs stays at three. Replay rejects the sixth result before timing. Run `node --test tests/v4-hdl.test.mjs` from the built repository to reproduce the experiment. Cases skip individually when a simulator is absent.

These checks cover the sampled arithmetic outputs. They do not establish equivalence over every possible input or estimate circuit performance. Use `.sv` for SystemVerilog and `.vhd` or `.vhdl` for VHDL. Fast Anything reserves `.v` for the V programming language.
