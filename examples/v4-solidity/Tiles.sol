// SPDX-License-Identifier: MIT
pragma solidity 0.9.0;

contract Tiles {
    function tileId(uint16 row, uint16 column) external pure returns (uint32) {
        return (uint32(row) << 16) | uint32(column);
    }
}
